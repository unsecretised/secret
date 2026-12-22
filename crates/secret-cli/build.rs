//! Puts Info.plist inside the program. macOS shows its texts when it asks for
//! access to Calendar and Reminders, and refuses without them.

fn main() {
    println!("cargo:rerun-if-changed=Info.plist");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        let folder = std::env::var("CARGO_MANIFEST_DIR").expect("set by Cargo");
        println!(
            "cargo:rustc-link-arg-bins=-Wl,-sectcreate,__TEXT,__info_plist,{folder}/Info.plist"
        );
    }
}
