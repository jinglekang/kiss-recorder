fn main() {
    let target = std::env::var("CARGO_CFG_TARGET_OS");
    if target.as_deref() == Ok("macos") {
        // cargo run 和发布的单文件程序都需要包含麦克风用途说明。
        let root = std::env::var("CARGO_MANIFEST_DIR").unwrap();
        println!("cargo:rerun-if-changed=assets/macos/Info.plist");
        println!(
            "cargo:rustc-link-arg-bin=kiss-recorder=-Wl,-sectcreate,__TEXT,__info_plist,{root}/assets/macos/Info.plist"
        );
        return;
    }
    if target.as_deref() != Ok("windows") {
        return;
    }

    println!("cargo:rerun-if-changed=assets/windows/app.rc");
    println!("cargo:rerun-if-changed=assets/windows/app.ico");
    embed_resource::compile_for(
        "assets/windows/app.rc",
        ["kiss-recorder"],
        embed_resource::ParamsIncludeDirs(["assets/windows"]),
    )
    .manifest_required()
    .expect("failed to embed the Windows application icon");
}
