//! Windows（mingw）：把 C++ 標準程式庫直接包進執行檔，不用另外附 libstdc++-6.dll
use std::path::Path;
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=models");
    // 認字模型（models/fetch.sh 下載）；沒有就放空檔，程式照樣能用，只是不認字
    for f in ["det.onnx", "rec.onnx", "words.txt"] {
        let to = Path::new(&std::env::var("OUT_DIR").unwrap()).join(f);
        if std::fs::copy(Path::new("models").join(f), &to).is_err() { println!("cargo:warning=沒有 models/{f}，這個版本不會認字"); std::fs::write(&to, "").unwrap() }
    }
    if std::env::var("TARGET").map_or(true, |t| !t.ends_with("windows-gnu")) { return }
    let out = std::env::var("OUT_DIR").unwrap();
    for cc in ["x86_64-w64-mingw32-gcc", "gcc"] {
        let Ok(o) = Command::new(cc).arg("-print-file-name=libstdc++.a").output() else { continue };
        let lib = String::from_utf8_lossy(&o.stdout).trim().to_string();
        // 資料夾裡只有靜態版，連結器就不會選到 DLL
        if Path::new(&lib).is_file() && std::fs::copy(&lib, Path::new(&out).join("libstdc++.a")).is_ok() {
            println!("cargo:rustc-link-search=native={out}");
            return;
        }
    }
}
