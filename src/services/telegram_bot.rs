//! Adaptor Telegram untuk alur inti di [`flow`]. Mengambil pesan dengan long polling, jadi tidak
//! perlu alamat publik atau HTTPS.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use laravel::Result;
use serde_json::Value;

use crate::config::services::BotSettings;
use crate::domain::lang::{self, Text, pick, tr};
use crate::domain::platform::Platform;
use crate::domain::session_machine::STATUS_COLLECTING_FIELDS;
use crate::services::background::{
    MESSAGE_TURN, PANIC_RESTART_WAIT, UserQueue, restart_after_panic,
};
use crate::services::flow::{
    self, CREATE_DOC_DONE, CREATE_DOC_PENDING, CreateDocClaim, IncomingPhoto, Person, Pressed,
};
use crate::services::photo_file::{self, Skipped};
use crate::services::telegram::{
    CallbackQuery, MAX_CALLBACK_BYTES, MAX_POPUP_CHARS, Message,
    TelegramClient, TelegramError, Update, User, to_plain,
};
use crate::services::ui::ButtonRows;

const HELP: Text = Text {
    en: "**DocBot guide (Telegram):**\n• `/start` — Choose a document and start a new draft\n• Send photos right here, several at once is fine. Send them as a **File** to keep the text in them sharp\n• `/status` — See what is in the draft\n• `/create_doc` — Create the document (PDF/DOCX) from the draft\n• `/skip` — Skip an optional field\n• `/cancel` — Cancel the draft\n• `/language` — Change the bot's language",
    id: "**Panduan DocBot (Telegram):**\n\
    • `/start` — Pilih dokumen dan mulai draft baru\n\
    • Kirim foto langsung di chat ini, boleh beberapa sekaligus. Kirim sebagai **File** supaya tulisan di foto tetap tajam\n\
    • `/status` — Lihat isi draft\n\
    • `/create_doc` — Buat dokumen (PDF/DOCX) dari draft\n\
    • `/skip` — Lewati isian opsional\n\
    • `/cancel` — Batalkan draft\n\
    • `/language` — Ganti bahasa bot",
};

/// Waits between attempts to show how Create Doc went.
const RESULT_RETRIES: [Duration; 3] = [
    Duration::from_secs(2),
    Duration::from_secs(10),
    Duration::from_secs(45),
];

const PRIVATE_ONLY: Text = Text {
    en: "This bot works in private chat. Open a chat with the bot, then type /start.",
    id: "Bot ini dipakai lewat chat pribadi. Buka chat dengan bot ini, lalu ketik /start.",
};

const TROUBLE: Text = Text {
    en: "Something went wrong, so your last message may not be saved. Check `/status` before sending it again.",
    id: "Ada gangguan, pesan terakhir mungkin belum tersimpan. Cek `/status` sebelum mengirimnya lagi.",
};

const GENERATING: Text = Text {
    en: "Your document is being prepared. Please wait until it is done.",
    id: "Dokumen Anda sedang disusun. Tunggu sampai selesai, ya.",
};

/// Waiting times of the polling loop. Production uses the default; tests shorten them.
#[doc(hidden)]
#[derive(Clone)]
pub struct PollOptions {
    /// How long Telegram holds a request open when there is nothing new.
    pub poll: Duration,
    /// Wait after each failure in a row, the last one repeating.
    pub backoff: [Duration; 5],
    /// Wait after Telegram rejected the token.
    pub rejected: Duration,
    /// Wait when another program polls with this token.
    pub conflict: Duration,
}

impl Default for PollOptions {
    fn default() -> Self {
        Self {
            // Telegram allows longer, but this also bounds how late a message can come through when
            // the connection dies.
            poll: Duration::from_secs(10),
            backoff: [1, 2, 5, 20, 60].map(Duration::from_secs),
            rejected: Duration::from_secs(5 * 60),
            conflict: Duration::from_secs(30),
        }
    }
}

/// Runs the Telegram bot until the process ends.
pub async fn serve_telegram(settings: BotSettings) {
    let run = || {
        let client = TelegramClient::new(&settings.telegram_token);
        poll_forever(client, settings.clone(), PollOptions::default())
    };
    restart_after_panic("Bot Telegram", run, PANIC_RESTART_WAIT).await
}

/// For [`serve_telegram`] and tests.
#[doc(hidden)]
pub async fn poll_forever(client: TelegramClient, settings: BotSettings, options: PollOptions) {
    let mut queue = UserQueue::default();
    let mut offset = None;
    let mut ready = false;
    let mut failures = 0;
    let mut lost_at = Instant::now();
    // The last lasting problem logged as ERROR, and when.
    let mut logged: Option<(&str, Instant)> = None;
    loop {
        let polled = async {
            if !ready {
                let bot = client.prepare().await?;
                tracing::info!(bot, "Telegram bot READY!");
            }
            // After a failure without waiting, to know at once that the connection is back.
            let wait = if failures > 0 { Duration::ZERO } else { options.poll };
            client.updates(offset, wait).await
        }
        .await;
        let updates = match polled {
            Ok(updates) => updates,
            Err(err) => {
                let (advice, wait) = match &err {
                    TelegramError::Unauthorized => (
                        Some(
                            "TELEGRAM_BOT_TOKEN salah atau sudah dicabut. Ambil token dari @BotFather, isi di Environment, lalu jalankan ulang bot.",
                        ),
                        options.rejected,
                    ),
                    TelegramError::Conflict => (
                        Some(
                            "Token Telegram ini sedang dipakai program lain. Jalankan bot Telegram di satu tempat saja.",
                        ),
                        options.conflict,
                    ),
                    _ => (
                        None,
                        options.backoff[failures.min(options.backoff.len() - 1)],
                    ),
                };
                if failures == 0 {
                    lost_at = Instant::now();
                }
                failures += 1;
                let news = advice.filter(|advice| {
                    logged.is_none_or(|(last, at)| {
                        last != *advice || at.elapsed() >= Duration::from_secs(60 * 60)
                    })
                });
                match news {
                    Some(advice) => {
                        logged = Some((advice, Instant::now()));
                        tracing::error!("Bot Telegram tidak bisa berjalan: {advice}");
                    }
                    // Connections drop now and then, and the next try nearly always works.
                    None if failures == 1 => tracing::info!(
                        error = %err,
                        retry_seconds = wait.as_secs(),
                        "Koneksi Telegram putus sebentar, menyambung lagi"
                    ),
                    None => tracing::warn!(
                        error = %err,
                        retry_seconds = wait.as_secs(),
                        "Bot Telegram terputus, mencoba lagi"
                    ),
                }
                tokio::time::sleep(wait).await;
                continue;
            }
        };
        if failures > 0 {
            let offline_seconds = format!("{:.1}", lost_at.elapsed().as_secs_f32());
            tracing::info!(offline_seconds, failures, "Bot Telegram tersambung lagi");
        }
        ready = true;
        failures = 0;
        // Unreadable updates are confirmed too, or they would come back forever.
        let newest = updates.iter().filter_map(|u| u["update_id"].as_i64()).max();
        offset = newest.map(|id| id + 1).or(offset);
        for work in plan(updates) {
            let (client, settings) = (client.clone(), settings.clone());
            queue.push(work.user_key(), MESSAGE_TURN, async move {
                if let Err(err) = handle(&client, &settings, work).await {
                    tracing::error!(error = %err, "Failed handling a Telegram update");
                }
            });
        }
    }
}

/// One thing to handle for a user.
#[derive(Debug)]
#[doc(hidden)]
pub enum Work {
    Message(Message),
    /// Photos sent together, such as an album, which Telegram delivers one by one.
    Photos {
        first: Message,
        photos: Vec<std::result::Result<Received, Skipped>>,
    },
    Pressed(CallbackQuery),
}

/// A photo whose label is fine.
#[derive(Debug)]
#[doc(hidden)]
pub struct Received {
    photo: IncomingPhoto,
    /// Sent as a file, and Telegram made no thumbnail of it, so only the file itself can tell.
    unproven: bool,
    name: Option<String>,
}

impl Work {
    fn user_key(&self) -> String {
        let id = match self {
            Self::Message(message) | Self::Photos { first: message, .. } => {
                message.from.as_ref().map(|user| user.id)
            }
            Self::Pressed(query) => Some(query.from.id),
        };
        Platform::Telegram.key(&id.unwrap_or(0).to_string())
    }
}

/// Groups a batch of updates into work. Photos of one user that directly follow each other become
/// one piece, so an album is saved and answered once.
#[doc(hidden)]
pub fn plan(updates: Vec<Value>) -> Vec<Work> {
    let mut works: Vec<Work> = Vec::new();
    // Each user's newest piece of work.
    let mut newest: HashMap<i64, usize> = HashMap::new();
    let updates: Vec<Update> = updates
        .into_iter()
        .filter_map(|update| serde_json::from_value(update).ok())
        .collect();
    // One caption for a whole album arrives on one of its photos, but belongs to all of them.
    // Several captions belong to their own photos (`None`).
    let mut albums: HashMap<String, Option<String>> = HashMap::new();
    for message in updates.iter().filter_map(|update| update.message.as_ref()) {
        if let (Some(album), Some(caption)) = (&message.media_group_id, caption_of(message)) {
            albums
                .entry(album.clone())
                .and_modify(|shared| *shared = None)
                .or_insert(Some(caption));
        }
    }
    for update in updates {
        let work = if let Some(query) = update.callback_query {
            Work::Pressed(query)
        } else if let Some(message) = update.message {
            let album = message.media_group_id.as_ref();
            let album_caption = album.and_then(|id| albums.get(id)?.as_ref());
            match photo_in(&message, album_caption) {
                Some(photo) => Work::Photos {
                    first: message,
                    photos: vec![photo],
                },
                None => Work::Message(message),
            }
        } else {
            continue;
        };
        let user = match &work {
            Work::Pressed(query) => query.from.id,
            Work::Message(message) | Work::Photos { first: message, .. } => match &message.from {
                Some(user) if !user.is_bot => user.id,
                _ => continue,
            },
        };
        let previous = newest.get(&user).map(|at| &mut works[*at]);
        match (previous, work) {
            (
                Some(Work::Photos { first, photos }),
                Work::Photos {
                    first: next,
                    photos: more,
                },
            ) if first.chat.id == next.chat.id => {
                photos.extend(more);
            }
            (_, work) => {
                works.push(work);
                newest.insert(user, works.len() - 1);
            }
        }
    }
    works
}

fn caption_of(message: &Message) -> Option<String> {
    let caption = message.caption.clone()?;
    (!caption.trim().is_empty()).then_some(caption)
}

/// The photo in a message, or why it can't be used. `None` when the message has no photo or file.
fn photo_in(
    message: &Message,
    album_caption: Option<&String>,
) -> Option<std::result::Result<Received, Skipped>> {
    let photo = |file_id: &str| IncomingPhoto {
        url: file_id.into(),
        id: None,
        caption: caption_of(message).or_else(|| album_caption.cloned()),
    };
    if let Some(largest) = message.photo.iter().max_by_key(|p| p.width * p.height) {
        return Some(Ok(Received {
            photo: photo(&largest.file_id),
            unproven: false,
            name: None,
        }));
    }
    let document = message.document.as_ref()?;
    let label = photo_file::check_label(
        document.mime_type.as_deref(),
        document.file_name.as_deref(),
        document.file_size,
    );
    Some(label.map(|()| Received {
        photo: photo(&document.file_id),
        unproven: document.thumbnail.is_none(),
        name: document.file_name.clone(),
    }))
}

#[doc(hidden)]
pub async fn handle(client: &TelegramClient, settings: &BotSettings, work: Work) -> Result<()> {
    lang::scope(lang::default(), handle_in_language(client, settings, work)).await
}

async fn handle_in_language(
    client: &TelegramClient,
    settings: &BotSettings,
    work: Work,
) -> Result<()> {
    if let Work::Message(message) | Work::Photos { first: message, .. } = &work
        && message.chat.is_private()
    {
        // At once, because the answer can take a moment. Only for show, so nothing waits for it.
        let (client, chat) = (client.clone(), message.chat.id);
        laravel::task::spawn(async move {
            let _ = client.show_typing(chat).await;
        });
    }
    let (chat, done) = match work {
        Work::Message(message) => (
            message.chat.clone(),
            handle_message(client, settings, message).await,
        ),
        Work::Photos { first, photos } => (
            first.chat.clone(),
            handle_photos(client, settings, first, photos).await,
        ),
        Work::Pressed(query) => return handle_button(client, settings, query).await,
    };
    // Telegram won't deliver the message again, so the user has to know.
    if done.is_err() && chat.is_private() {
        let _ = client.send_message(chat.id, &TROUBLE, &Vec::new()).await;
    }
    done
}

/// Tells someone who is not on the whitelist why the bot does nothing.
async fn refuse(client: &TelegramClient, chat: i64, person: &Person) -> Result<()> {
    let text = tr!("Sorry, your Telegram account is not allowed to use this bot yet.\n\nYour Telegram ID: `{}`\nAsk an admin to add it in the web admin, menu **Whitelist**, with platform **Telegram**.", "Maaf, akun Telegram Anda belum diizinkan memakai bot ini.\n\nID Telegram Anda: `{}`\nMinta admin menambahkannya di web admin, menu **Whitelist**, dengan platform **Telegram**.",
        Platform::id_of(&person.key)
    );
    client.send_message(chat, &text, &Vec::new()).await?;
    Ok(())
}

/// Only the newest message with buttons keeps them, so it is always clear which one counts. Call
/// this once message `now` took over, with or without buttons of its own.
async fn retire_buttons(client: &TelegramClient, chat: i64, now: i64, has_buttons: bool) {
    let previous = client.swap_newest_prompt(chat, has_buttons.then_some(now));
    if let Some(old) = previous.filter(|old| *old != now) {
        remove_buttons(client, chat, old).await;
    }
}

async fn remove_buttons(client: &TelegramClient, chat: i64, message: i64) {
    if let Err(err) = client.remove_buttons(chat, message).await {
        tracing::debug!(error = %err, "Old buttons stay visible");
    }
}

async fn handle_message(
    client: &TelegramClient,
    settings: &BotSettings,
    message: Message,
) -> Result<()> {
    let chat = message.chat.id;
    let text = message.text.as_deref().unwrap_or("").trim();
    // `/start@nama_bot` is how groups address one bot among several.
    let command = text
        .split_whitespace()
        .next()
        .filter(|word| word.starts_with('/'))
        .map(|word| word.split('@').next().unwrap_or(word).to_ascii_lowercase());
    if !message.chat.is_private() {
        if command.as_deref() == Some("/start") {
            client.send_message(chat, &PRIVATE_ONLY, &Vec::new()).await?;
        }
        return Ok(());
    }
    let Some(person) = message.from.as_ref().map(User::person) else {
        return Ok(());
    };
    let key = &person.key;
    let about_draft = matches!(
        command.as_deref(),
        None | Some("/status" | "/cancel" | "/skip")
    );
    let drafts = async {
        if about_draft {
            flow::current_drafts(key).await
        } else {
            Ok((None, false))
        }
    };
    let (access, (draft, generating)) =
        tokio::try_join!(flow::check_access(settings, &person), drafts)?;
    if access.is_none() {
        return refuse(client, chat, &person).await;
    }
    if text.is_empty() {
        let only = pick("This bot only takes photos and text.", "Bot ini hanya menerima foto dan teks.");
        client.send_message(chat, only, &Vec::new()).await?;
        return Ok(());
    }
    if generating {
        client.send_message(chat, &GENERATING, &Vec::new()).await?;
        return Ok(());
    }

    let (content, rows) = match command.as_deref() {
        Some("/start") => {
            let (content, select, rows) = flow::build_start_prompt(key).await?;
            if let Some(select) = &select {
                let menu = client.send_select(chat, &content, select).await?;
                retire_buttons(client, chat, menu, true).await;
                return Ok(());
            }
            (content, rows)
        }
        Some("/language") => {
            // Not `send_step`: the draft's step keeps its buttons.
            let (content, rows) = flow::language_prompt();
            client.send_message(chat, &content, &rows).await?;
            return Ok(());
        }
        Some("/help") => (HELP.into(), Vec::new()),
        Some("/status") => flow::build_status_prompt(key).await?,
        Some("/cancel") => {
            let (content, _) = flow::reply_parts(flow::cancel_active_session(key).await?);
            let sent = client.send_message(chat, &content, &Vec::new()).await?;
            retire_buttons(client, chat, sent, false).await;
            return Ok(());
        }
        Some("/skip") => flow::reply_parts(flow::skip_current_field(key, None).await?),
        Some("/create_doc" | "/done") => match flow::claim_for_create_doc(key, None).await? {
            Ok(claim) => {
                let pending = client
                    .send_message(chat, &CREATE_DOC_PENDING, &Vec::new())
                    .await;
                let pending = match pending {
                    Ok(id) => id,
                    Err(err) => {
                        flow::release_claim(&claim).await;
                        return Err(err.into());
                    }
                };
                return create_doc(client, chat, pending, &person, &claim).await;
            }
            Err(notice) => (notice, Vec::new()),
        },
        Some(_) => (
            pick("Unknown command. Type `/help` for the guide.", "Perintah tidak dikenal. Ketik `/help` untuk panduan.").into(),
            Vec::new(),
        ),
        None => {
            match &draft {
                Some(session) if session.status == STATUS_COLLECTING_FIELDS => {
                    flow::reply_parts(flow::submit_field_value(key, None, text).await?)
                }
                Some(_) => (
                    pick("Send photos for this draft, or `/create_doc` when it is complete. `/status` shows what is in it.", "Kirim foto untuk draft ini, atau `/create_doc` kalau sudah lengkap. `/status` menampilkan isinya.")
                        .into(),
                    Vec::new(),
                ),
                None => (
                    pick("There is no draft yet. Type `/start` to choose a document.", "Belum ada draft. Ketik `/start` untuk memilih dokumen.").into(),
                    Vec::new(),
                ),
            }
        }
    };
    send_step(client, chat, &content, rows, draft.map(|draft| draft.id)).await
}

/// Sends the next step of `draft`, whose buttons only work for that draft.
async fn send_step(
    client: &TelegramClient,
    chat: i64,
    content: &str,
    mut rows: ButtonRows,
    draft: Option<i64>,
) -> Result<()> {
    if let Some(draft) = draft {
        rows = flow::tie_rows(draft, rows, MAX_CALLBACK_BYTES);
    }
    let sent = client.send_message(chat, content, &rows).await?;
    // A notice without buttons leaves the step it is about usable.
    if !rows.is_empty() {
        retire_buttons(client, chat, sent, true).await;
    }
    Ok(())
}

async fn handle_photos(
    client: &TelegramClient,
    settings: &BotSettings,
    first: Message,
    photos: Vec<std::result::Result<Received, Skipped>>,
) -> Result<()> {
    if !first.chat.is_private() {
        return Ok(());
    }
    let Some(person) = first.from.as_ref().map(User::person) else {
        return Ok(());
    };
    let chat = first.chat.id;
    let (access, (draft, generating)) = tokio::try_join!(
        flow::check_access(settings, &person),
        flow::current_drafts(&person.key)
    )?;
    if access.is_none() {
        return refuse(client, chat, &person).await;
    }
    // Nothing is saved without a free draft, so then nothing needs a closer look either.
    let look = draft.is_some() && !generating;
    let looks = photos.into_iter().map(|photo| async move {
        let received = photo?;
        if look && received.unproven && !client.is_image(&received.photo.url).await {
            return Err(Skipped::not_an_image(received.name.as_deref()));
        }
        Ok(received.photo)
    });
    let (mut usable, mut skipped) = (Vec::new(), Vec::new());
    for photo in futures_util::future::join_all(looks).await {
        match photo {
            Ok(photo) => usable.push(photo),
            Err(file) => skipped.push(file),
        }
    }
    let notice = photo_file::skipped_notice(&skipped);
    if usable.is_empty() {
        client.send_message(chat, &notice, &Vec::new()).await?;
        return Ok(());
    }
    if generating {
        let text = tr!("{GENERATING} This photo was not saved.", "{GENERATING} Foto ini tidak disimpan.");
        client.send_message(chat, &text, &Vec::new()).await?;
        return Ok(());
    }
    let (chat_id, message_id) = (chat.to_string(), first.message_id.to_string());
    let draft_id = draft.as_ref().map(|draft| draft.id);
    let (content, rows) = flow::save_photos(
        draft,
        &person.key,
        &usable,
        Some(&chat_id),
        Some(&message_id),
    )
    .await?;
    let content = if notice.is_empty() {
        content
    } else {
        format!("{content}\n\n{notice}")
    };
    send_step(client, chat, &content, rows, draft_id).await
}

async fn handle_button(
    client: &TelegramClient,
    settings: &BotSettings,
    query: CallbackQuery,
) -> Result<()> {
    let person = query.from.person();
    // Buttons only ever go to private chats; one from elsewhere was forwarded.
    let message = query.message.filter(|message| message.chat.is_private());
    let (Some(message), Some(_)) = (message, flow::check_access(settings, &person).await?) else {
        let _ = client
            .answer_callback(
                &query.id,
                Some(pick("Your account is not allowed to use this bot yet.", "Akun Anda belum diizinkan memakai bot ini.")),
            )
            .await;
        return Ok(());
    };
    let chat = message.chat.id;
    let data = query.data.as_deref().unwrap_or("");
    if let Some(chosen) = flow::language_choice(data) {
        let content = flow::choose_language(&person.key, chosen).await?;
        let no_rows = Vec::new();
        let (_, shown, menu) = tokio::join!(
            client.answer_callback(&query.id, None),
            replace(client, chat, message.message_id, &content, &no_rows),
            client.set_chat_commands(chat),
        );
        if let Err(err) = menu {
            tracing::debug!(error = %err, "The command menu keeps its old language");
        }
        shown?;
        return Ok(());
    }
    let pressed = flow::press_button(&person.key, data).await;
    // Whatever happens next, the button must stop spinning. Telegram refuses answers to presses
    // that waited too long, for example while the bot was down; the press itself still counts.
    let stop_spinning = async || client.answer_callback(&query.id, None).await;

    match pressed {
        Err(err) => {
            let popup = pick("Something went wrong. Try again in a moment.", "Terjadi kesalahan. Coba lagi sebentar.");
            let _ = client.answer_callback(&query.id, Some(popup)).await;
            return Err(err);
        }
        // The next step takes the place of the message, so a used button can't be pressed again.
        Ok(Pressed::Reply(Ok((content, rows)))) => {
            let show = async {
                let rows = match flow::tied_draft(data) {
                    Some((_, draft)) => flow::tie_rows(draft, rows, MAX_CALLBACK_BYTES),
                    None => flow::tie_to_draft(&person.key, rows, MAX_CALLBACK_BYTES).await?,
                };
                let shown = replace(client, chat, message.message_id, &content, &rows).await?;
                retire_buttons(client, chat, shown, !rows.is_empty()).await;
                Ok::<_, laravel::Error>(())
            };
            let (_, shown) = tokio::join!(stop_spinning(), show);
            shown?;
        }
        Ok(Pressed::Reply(Err(notice))) => {
            let popup = to_plain(&notice);
            let short = Some(popup.as_str()).filter(|p| p.chars().count() <= MAX_POPUP_CHARS);
            let answered = client.answer_callback(&query.id, short).await.is_ok();
            if short.is_none() || !answered {
                client.send_message(chat, &notice, &Vec::new()).await?;
            }
            // These buttons can never work again.
            if [flow::OLD_BUTTON, flow::DRAFT_INACTIVE, flow::STEP_STALE]
                .iter()
                .any(|text| text.is(&notice))
            {
                remove_buttons(client, chat, message.message_id).await;
            }
        }
        Ok(Pressed::CreateDoc(claim)) => {
            let no_rows = Vec::new();
            let show = replace(
                client,
                chat,
                message.message_id,
                &CREATE_DOC_PENDING,
                &no_rows,
            );
            let (_, shown) = tokio::join!(stop_spinning(), show);
            let pending = match shown {
                Ok(id) => id,
                Err(err) => {
                    flow::release_claim(&claim).await;
                    return Err(err.into());
                }
            };
            create_doc(client, chat, pending, &person, &claim).await?;
        }
    }
    Ok(())
}

/// Edits a message, or sends a new one when Telegram no longer lets the bot edit it. Returns the
/// id of the message that now has the content.
async fn replace(
    client: &TelegramClient,
    chat: i64,
    message_id: i64,
    content: &str,
    rows: &ButtonRows,
) -> std::result::Result<i64, TelegramError> {
    match client.edit_message(chat, message_id, content, rows).await {
        Ok(()) => Ok(message_id),
        Err(TelegramError::Api { .. }) => client.send_message(chat, content, rows).await,
        Err(err) => Err(err),
    }
}

/// Generates the claimed draft and sends it; message `pending` tells how it went.
async fn create_doc(
    client: &TelegramClient,
    chat: i64,
    pending: i64,
    person: &Person,
    claim: &CreateDocClaim,
) -> Result<()> {
    let generate = flow::create_doc(client, person, claim, async |file| {
        client.send_document(chat, file).await
    });
    let (sent, ()) = tokio::join!(generate, retire_buttons(client, chat, pending, false));
    let (content, rows) = match sent {
        Ok(()) => (CREATE_DOC_DONE.to_string(), Vec::new()),
        Err(failure) => {
            tracing::error!(
                error = %failure.message,
                retryable = failure.retryable,
                "Telegram create_doc failed"
            );
            flow::create_doc_failure_reply(
                &failure.message,
                true,
                failure.retryable,
                claim.session_id,
            )
        }
    };
    // The message still says "please wait", so a short network failure must not be the end.
    let mut waits = RESULT_RETRIES.into_iter();
    let shown = loop {
        let shown = replace(client, chat, pending, &content, &rows).await;
        match (&shown, waits.next()) {
            (Err(TelegramError::Network(_)), Some(wait)) => tokio::time::sleep(wait).await,
            _ => break shown?,
        }
    };
    if !rows.is_empty() {
        retire_buttons(client, chat, shown, true).await;
    }
    Ok(())
}
