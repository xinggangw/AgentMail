// Windows 静态 CRT 链接指令，与 tauri-build 的 static_vcruntime 保持一致。
//
// 背景：主包的 tauri-build 会把一个近乎空的 msvcrt.lib stub 写进自己的 OUT_DIR 并
// 注入 /NODEFAULTLIB:msvcrt.lib、/DEFAULTLIB:libcmt.lib 等参数（强制静态 CRT，
// 让 agentmail-app.exe 不依赖 vcruntime140.dll）。但 cargo 的 rustc-link-search 会
// 传播给依赖方，而 rustc-link-arg 不会——于是本 CLI 包链接时会搜到那个 stub，
// 却没有配套的静态 CRT 指令，链接直接炸掉（_fltused / __CxxFrameHandler3 等缺失）。
// 这里补齐同一份指令。stub 本体由主包 build script 提供（agentmail 是本包的依赖，
// 其 build script 必定先运行）。
//
// 参考 tauri-build src/static_vcruntime.rs（MIT/Apache-2.0），
// 上游来自 https://github.com/ChrisDenton/static_vcruntime/

fn main() {
    // 仅 MSVC 工具链需要；GNU/macOS 无此问题
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() != Ok("msvc") {
        return;
    }
    // 与 tauri-build 相同的库选择：禁用动态/调试 CRT，启用静态 CRT
    for lib in [
        "libvcruntimed.lib",
        "vcruntime.lib",
        "vcruntimed.lib",
        "libcmtd.lib",
        "msvcrt.lib",
        "msvcrtd.lib",
        "libucrt.lib",
        "libucrtd.lib",
    ] {
        println!("cargo:rustc-link-arg=/NODEFAULTLIB:{lib}");
    }
    for lib in ["libcmt.lib", "libvcruntime.lib", "ucrt.lib"] {
        println!("cargo:rustc-link-arg=/DEFAULTLIB:{lib}");
    }
}
