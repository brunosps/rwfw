// `embed_templates!` compiles `web/templates` into the module, and `include_str!` tracks only the
// files it already holds: a new template must rebuild the crate too. The same for the catalogs
// `embed_locales!` compiles from `web/locales`.
fn main() {
    println!("cargo:rerun-if-changed=web/templates");
    println!("cargo:rerun-if-changed=web/locales");
}
