// `embed_locales!` compiles `web/locales` into the module, and `include_str!` tracks only the files
// it already holds: a new catalog must rebuild the crate too.
fn main() {
    println!("cargo:rerun-if-changed=web/locales");
}
