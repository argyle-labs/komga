
#[allow(dead_code)]
#[path = "src/operations.rs"]
mod operations;

fn main() {
    println!("cargo:rerun-if-changed=src/operations.rs");
    println!("cargo:rerun-if-changed=specs/komga.openapi.json");
    let specs_dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("specs");
    let paths = operations::paths();
    plugin_toolkit_build::openapi::generate_selected(&specs_dir, "komga", &[("komga", &paths)])
        .expect("komga openapi codegen");
}
