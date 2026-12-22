use std::fs::{self, File};
use std::path::PathBuf;

use tdoc::asciidoc;

fn collect_asciidoc_fixtures() -> Vec<PathBuf> {
    let mut fixtures: Vec<PathBuf> = fs::read_dir("tests/data/asciidoc")
        .expect("AsciiDoc fixtures")
        .map(|entry| entry.expect("AsciiDoc fixture").path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "adoc"))
        .collect();
    fixtures.sort();
    fixtures
}

#[test]
fn asciidoc_import_snapshots() {
    let mut settings = insta::Settings::clone_current();
    settings.set_snapshot_path("snapshots/asciidoc/import");
    settings.set_prepend_module_to_snapshot(false);
    settings.bind(|| {
        let fixtures = collect_asciidoc_fixtures();
        assert!(
            !fixtures.is_empty(),
            "expected AsciiDoc fixtures under tests/data/asciidoc"
        );

        for path in fixtures {
            let document = {
                let file = File::open(&path).expect("unable to open AsciiDoc fixture");
                asciidoc::parse(file).expect("failed to parse AsciiDoc fixture")
            };

            let mut rendered = Vec::new();
            // Unlike FTML, HTML has tables and definition lists.
            tdoc::html::write(&mut rendered, &document).expect("failed to render HTML snapshot");

            let snapshot_name = format!(
                "{}.html",
                path.file_stem()
                    .and_then(|stem| stem.to_str())
                    .unwrap_or_default()
            );

            insta::assert_binary_snapshot!(snapshot_name.as_str(), rendered);
        }
    });
}
