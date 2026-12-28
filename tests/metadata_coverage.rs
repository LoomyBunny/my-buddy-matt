// Pre-integration harness for the self-contained workstream module. It lets
// `cargo test --test metadata_coverage` run without editing shared src/lib.rs.
// The main integration can retain this harness or remove it after exporting
// the module from the library to avoid compiling these unit tests twice.
#[path = "../src/metadata_coverage.rs"]
mod metadata_coverage;
