//! Alleen Windows: PDFium linken (SPEC §10.3). Zet `CROVUS_PDFIUM_LIB` op de map met `pdfium.dll.lib`
//! (pdfium-binaries); `pdfium.dll` zelf komt naast de binary (installer).
fn main() {
    println!("cargo:rerun-if-env-changed=CROVUS_PDFIUM_LIB");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    if let Ok(dir) = std::env::var("CROVUS_PDFIUM_LIB") {
        println!("cargo:rustc-link-search=native={dir}");
        let import_lib = std::path::Path::new(&dir).join("pdfium.dll.lib").is_file();
        println!(
            "cargo:rustc-link-lib=dylib={}",
            if import_lib { "pdfium.dll" } else { "pdfium" }
        );
    } else {
        println!("cargo:rustc-link-lib=dylib=pdfium");
    }
}
