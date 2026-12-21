fn main() {
    println!("cargo::rerun-if-changed=database/migrations");
    println!("cargo::rerun-if-changed=resources/templates");
    println!("cargo::rerun-if-changed=resources/views");
}
