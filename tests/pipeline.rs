//! Full-process language-server integration tests.

mod pipeline {
    mod analysis;
    mod call_presentation;
    mod coalescing_update;
    mod counted_loop;
    mod hierarchies;
    mod init_file;
    mod lsp;
    mod package_documentation;
    mod package_exports;
    mod package_imports;
    mod revisions;
    mod workspace_files;
}
mod support;
