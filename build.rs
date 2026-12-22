fn main() {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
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
