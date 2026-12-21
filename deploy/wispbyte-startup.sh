#!/bin/bash
# Startup command untuk server Wispbyte (image ghcr.io/parkervcp/yolks:rust_latest).
# Salin baris perintah di bawah (satu baris panjang) ke:
#   Configuration -> Startup -> Startup Command
#
# Yang dilakukan:
#   1. Unduh build terbaru dari GitHub Release "docbot-latest" repo public
#      ardnoan/discord-document-bot (dibuat oleh .github/workflows/docbot-release.yml).
#      Repo public, jadi tidak perlu token.
#   2. Kalau unduhan gagal, tetap jalan memakai binary yang sudah ada.
#   3. Jalankan migrasi, seeder, lalu web server + Gateway Discord.

cd /home/container; curl -fsSL -o docbot.tar.gz https://github.com/ardnoan/discord-document-bot/releases/download/docbot-latest/docbot-linux-x86_64.tar.gz && tar xzf docbot.tar.gz && rm -f docbot.tar.gz && echo "DocBot: build terbaru terpasang" || echo "DocBot: unduhan gagal, pakai binary lama"; chmod +x ./discord-doc-bot && ./discord-doc-bot migrate --force && ./discord-doc-bot bot:seed && exec ./discord-doc-bot
