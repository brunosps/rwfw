// `embed_templates!` compiles `web/templates` into the module, and `include_str!` tracks only the
// files it already holds: a new template must rebuild the crate too.
fn main() {
    println!("cargo:rerun-if-changed=web/templates");
}
