fn main() {
    // Windows 目标：把 mijia.res（内嵌 PE 图标）链接进最终可执行文件。
    // 用绝对路径：cargo 配置里的相对 link-arg 会污染依赖 build script 的链接（cwd 在 build 目录）。
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let manifest = std::env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR");
        println!("cargo:rustc-link-arg={}/mijia.res", manifest.replace('\\', "/"));
    }
}
