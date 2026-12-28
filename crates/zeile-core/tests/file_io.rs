//! Encoding-preserving load/save, atomic writes, and disk conflict detection.

mod common;

use std::fs;
use std::time::{Duration, SystemTime};

use common::{TempDir, feed};
use zeile_core::{
    ByteOffset, ChangeSet, CommandOutcome, DiskState, DocumentText, Edit, LineEnding, SaveError,
    SelectionSet, TextDocument, TextEncoding, Transaction, Workspace,
};

fn utf16(text: &str, little: bool) -> Vec<u8> {
    let mut out = if little {
        vec![0xFF, 0xFE]
    } else {
        vec![0xFE, 0xFF]
    };
    for u in text.encode_utf16() {
        out.extend(if little {
            u.to_le_bytes()
        } else {
            u.to_be_bytes()
        });
    }
    out
}

fn insert_at_start(doc: &mut TextDocument, s: &str) {
    let tx = Transaction::new(ChangeSet::new(vec![Edit::insert(ByteOffset(0), s)]).expect("valid"));
    doc.apply_transaction(&tx, &SelectionSet::single(ByteOffset(0)))
        .expect("applies");
}

fn set_mtime(path: &std::path::Path, t: SystemTime) {
    fs::File::options()
        .write(true)
        .open(path)
        .and_then(|f| f.set_modified(t))
        .expect("set mtime");
}

#[test]
fn encodings_round_trip_exactly() {
    let dir = TempDir::new("roundtrip");
    let cases: Vec<(&str, Vec<u8>, TextEncoding, LineEnding)> = vec![
        (
            "lf.rs",
            b"fn main() {\n    println!(\"hi\");\n}\n".to_vec(),
            TextEncoding::Utf8,
            LineEnding::Lf,
        ),
        (
            "mixed.txt",
            b"a\r\nb\nc\r\nd\r\n".to_vec(),
            TextEncoding::Utf8,
            LineEnding::CrLf,
        ),
        (
            "cr.txt",
            b"old\rmac\r".to_vec(),
            TextEncoding::Utf8,
            LineEnding::Cr,
        ),
        (
            "bom.txt",
            [&[0xEF, 0xBB, 0xBF][..], "x\r\ny 日本".as_bytes()].concat(),
            TextEncoding::Utf8Bom,
            LineEnding::CrLf,
        ),
        (
            "le.txt",
            utf16("héllo 日本 👍\r\n", true),
            TextEncoding::Utf16Le,
            LineEnding::CrLf,
        ),
        (
            "be.txt",
            utf16("héllo 日本 👍\n", false),
            TextEncoding::Utf16Be,
            LineEnding::Lf,
        ),
        (
            "cp1252.txt",
            b"caf\xe9 \x80 na\xefve\r\n\x81\x8d\x8f\x90\x9d".to_vec(),
            TextEncoding::Windows1252,
            LineEnding::CrLf,
        ),
        ("empty.txt", Vec::new(), TextEncoding::Utf8, LineEnding::Lf),
    ];
    for (name, bytes, encoding, line_ending) in cases {
        let path = dir.path().join(name);
        fs::write(&path, &bytes).expect("write fixture");
        let mut doc = TextDocument::open(&path).expect("loads");
        assert_eq!(doc.text().encoding(), encoding, "{name}");
        assert_eq!(doc.text().line_ending(), line_ending, "{name}");
        assert_eq!(doc.check_disk_conflict(), DiskState::Clean, "{name}");
        doc.save().expect("saves");
        assert_eq!(
            fs::read(&path).expect("read back"),
            bytes,
            "{name}: unchanged save is exact"
        );

        insert_at_start(&mut doc, "Zé\n");
        assert!(doc.is_modified());
        doc.save().expect("saves edit");
        assert!(!doc.is_modified());
        let reloaded = DocumentText::load(&path).expect("reloads");
        assert_eq!(reloaded.encoding(), encoding, "{name}: encoding preserved");
        assert_eq!(reloaded.to_string(), doc.text().to_string(), "{name}");
        assert_eq!(doc.check_disk_conflict(), DiskState::Clean, "{name}");
    }
    let leftovers: Vec<String> = dir
        .entries()
        .into_iter()
        .filter(|e| e.contains(".tmp"))
        .collect();
    assert!(
        leftovers.is_empty(),
        "temp files left behind: {leftovers:?}"
    );
}

#[test]
fn malformed_utf16_is_rejected() {
    let bytes = [0xFF, 0xFE, 0x00, 0xD8, 0x41, 0x00]; // lone high surrogate
    assert!(DocumentText::from_bytes(&bytes).is_err());
}

#[test]
fn unencodable_text_fails_without_touching_the_file() {
    let dir = TempDir::new("unencodable");
    let path = dir.path().join("cp.txt");
    fs::write(&path, b"caf\xe9").expect("write");
    let mut doc = TextDocument::open(&path).expect("loads");
    insert_at_start(&mut doc, "日本 ");
    assert!(matches!(
        doc.save(),
        Err(SaveError::Unencodable(TextEncoding::Windows1252))
    ));
    assert_eq!(fs::read(&path).expect("read"), b"caf\xe9");
    assert_eq!(dir.entries(), vec!["cp.txt".to_owned()]);
}

#[test]
fn disk_conflicts_are_detected() {
    let dir = TempDir::new("conflict");
    let path = dir.path().join("notes.md");
    fs::write(&path, "one\n").expect("write");
    let mut doc = TextDocument::open(&path).expect("loads");
    assert_eq!(doc.check_disk_conflict(), DiskState::Clean);

    // Touching without changing content stays clean (hash fallback).
    set_mtime(&path, SystemTime::now() + Duration::from_secs(5));
    assert_eq!(doc.check_disk_conflict(), DiskState::Clean);

    // Same length, different content, new mtime.
    fs::write(&path, "two\n").expect("write");
    set_mtime(&path, SystemTime::now() + Duration::from_secs(10));
    assert_eq!(doc.check_disk_conflict(), DiskState::ExternallyModified);

    insert_at_start(&mut doc, "local ");
    assert_eq!(doc.check_disk_conflict(), DiskState::Conflict);

    fs::remove_file(&path).expect("remove");
    assert_eq!(doc.check_disk_conflict(), DiskState::Missing);

    doc.save().expect("recreates the file");
    assert_eq!(doc.check_disk_conflict(), DiskState::Clean);
    assert_eq!(fs::read_to_string(&path).expect("read"), "local one\n");

    // Reload pulls disk content in as one undoable change.
    fs::write(&path, "from disk\n").expect("write");
    set_mtime(&path, SystemTime::now() + Duration::from_secs(20));
    assert_eq!(doc.check_disk_conflict(), DiskState::ExternallyModified);
    doc.reload_from_disk(&SelectionSet::single(ByteOffset(0)))
        .expect("reloads");
    assert_eq!(doc.text().to_string(), "from disk\n");
    assert!(!doc.is_modified());
    assert_eq!(doc.check_disk_conflict(), DiskState::Clean);
    doc.undo().expect("consistent");
    assert_eq!(doc.text().to_string(), "local one\n");
}

#[test]
fn workspace_save_refuses_to_clobber_external_changes() {
    let dir = TempDir::new("ws-save");
    let path = dir.path().join("main.rs");
    fs::write(&path, "fn main() {}\n").expect("write");
    let mut ws = Workspace::new();
    let id = ws.open_file(&path).expect("opens");
    assert_eq!(ws.open_file(&path).expect("reuses"), id);
    assert_eq!(
        ws.active_document().map(TextDocument::language),
        Some(zeile_core::LanguageId::Rust)
    );
    feed(&mut ws, "i// hi\n<esc>");
    feed(&mut ws, ":w<ret>");
    assert_eq!(
        fs::read_to_string(&path).expect("read"),
        "// hi\nfn main() {}\n"
    );
    assert!(ws.status().is_some_and(|s| s.text.starts_with("written")));

    fs::write(&path, "changed elsewhere\n").expect("write");
    set_mtime(&path, SystemTime::now() + Duration::from_secs(30));
    feed(&mut ws, "ix<esc>");
    let out = feed(&mut ws, ":w<ret>");
    assert!(matches!(out.last(), Some(CommandOutcome::Failed(m)) if m.contains("changed on disk")));
    assert_eq!(
        fs::read_to_string(&path).expect("read"),
        "changed elsewhere\n"
    );
    feed(&mut ws, ":w!<ret>");
    assert_eq!(
        fs::read_to_string(&path).expect("read"),
        "// hi\nxfn main() {}\n"
    );

    // A new file path opens as an empty buffer and is created on save.
    let fresh = dir.path().join("new.toml");
    ws.open_file(&fresh).expect("opens missing file");
    feed(&mut ws, "ia = 1<esc>");
    assert_eq!(
        ws.execute_command(zeile_core::CommandId::SaveAll),
        CommandOutcome::Handled
    );
    assert_eq!(fs::read_to_string(&fresh).expect("read"), "a = 1");
}

#[cfg(unix)]
#[test]
fn atomic_save_keeps_symlinks_and_permissions() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let dir = TempDir::new("symlink");
    let target = dir.path().join("real.txt");
    let link = dir.path().join("link.txt");
    fs::write(&target, "abc\n").expect("write");
    fs::set_permissions(&target, fs::Permissions::from_mode(0o640)).expect("chmod");
    symlink(&target, &link).expect("symlink");
    let mut doc = TextDocument::open(&link).expect("loads via link");
    insert_at_start(&mut doc, "x");
    doc.save().expect("saves");
    assert!(
        fs::symlink_metadata(&link)
            .expect("meta")
            .file_type()
            .is_symlink()
    );
    assert_eq!(fs::read_to_string(&target).expect("read"), "xabc\n");
    let mode = fs::metadata(&target).expect("meta").permissions().mode() & 0o777;
    assert_eq!(mode, 0o640);
    assert_eq!(doc.check_disk_conflict(), DiskState::Clean);
}

#[cfg(unix)]
#[test]
fn atomic_save_keeps_private_files_private() {
    use std::os::unix::fs::PermissionsExt;
    let dir = TempDir::new("private");
    let path = dir.path().join("secret.env");
    fs::write(&path, "TOKEN=1\n").expect("write");
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).expect("chmod");
    let mut doc = TextDocument::open(&path).expect("loads");
    insert_at_start(&mut doc, "# x\n");
    doc.save().expect("saves");
    let mode = fs::metadata(&path).expect("meta").permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);
    assert_eq!(fs::read_to_string(&path).expect("read"), "# x\nTOKEN=1\n");
}

#[test]
fn write_to_another_existing_path_needs_force() {
    let dir = TempDir::new("save-as");
    let own = dir.path().join("own.txt");
    let other = dir.path().join("other.txt");
    fs::write(&own, "mine\n").expect("write");
    fs::write(&other, "keep me\n").expect("write");
    let mut ws = Workspace::new();
    ws.open_file(&own).expect("opens");
    feed(&mut ws, "ix<esc>");

    let out = feed(&mut ws, &format!(":w {}<ret>", other.display()));
    assert!(
        matches!(out.last(), Some(CommandOutcome::Failed(m)) if m.contains("File already exists")),
        "{out:?}"
    );
    assert_eq!(fs::read_to_string(&other).expect("read"), "keep me\n");

    let out = feed(&mut ws, &format!(":w! {}<ret>", other.display()));
    assert_eq!(out.last(), Some(&CommandOutcome::Handled));
    assert_eq!(fs::read_to_string(&other).expect("read"), "xmine\n");
    assert_eq!(
        ws.active_document().and_then(TextDocument::path),
        Some(other.as_path()),
        "the buffer adopts the new path"
    );

    // A new path is written without force.
    let fresh = dir.path().join("fresh.txt");
    let out = feed(&mut ws, &format!(":w {}<ret>", fresh.display()));
    assert_eq!(out.last(), Some(&CommandOutcome::Handled));
    assert_eq!(fs::read_to_string(&fresh).expect("read"), "xmine\n");
}

#[test]
fn a_typed_path_starts_in_the_project() {
    let dir = TempDir::new("typed-path");
    let (home, project) = (dir.path().join("home"), dir.path().join("home/project"));
    fs::create_dir_all(project.join("src")).expect("create");
    fs::write(project.join("src/a.txt"), "in the project\n").expect("write");
    fs::write(home.join("b.txt"), "at home\n").expect("write");
    let mut ws = Workspace::new();
    ws.set_folders(Some(project.clone()), Some(home.clone()));
    let mut run = |line: &str| {
        feed(&mut ws, &format!(":{line}<ret>"));
        let doc = ws.active_document().expect("a file");
        (
            doc.path().expect("a path").to_path_buf(),
            doc.text().to_string(),
        )
    };
    let a = (project.join("src/a.txt"), "in the project\n".to_owned());
    let b = (home.join("b.txt"), "at home\n".to_owned());
    assert_eq!(run("open src/a.txt"), a);
    assert_eq!(run("open ../b.txt"), b);
    assert_eq!(run(&format!("open {}", a.0.display())), a);
    assert_eq!(run("open ~/b.txt"), b);
    assert_eq!(run("w src/c.txt").0, project.join("src/c.txt"));
    assert_eq!(run("w ~/d.txt").0, home.join("d.txt"));
    assert!(project.join("src/c.txt").is_file() && home.join("d.txt").is_file());
}

#[test]
fn the_save_message_leaves_out_the_project_and_home_folders() {
    let dir = TempDir::new("save-message");
    let (home, project) = (dir.path().join("home"), dir.path().join("home/project"));
    fs::create_dir_all(project.join("db")).expect("create");
    let mut ws = Workspace::new();
    ws.set_folders(Some(project.clone()), Some(home.clone()));
    feed(&mut ws, "ix<esc>");
    let mut save = |path: &std::path::Path| {
        feed(&mut ws, &format!(":w {}<ret>", path.display()));
        ws.status().map(|s| s.text.clone()).unwrap_or_default()
    };
    let shown = |parts: &[&str]| {
        let path: std::path::PathBuf = parts.iter().collect();
        format!("written {} (1 bytes)", path.display())
    };
    let inside = project.join("db/schema.sql");
    assert_eq!(save(&inside), shown(&["db", "schema.sql"]));
    // The second save goes to the file the buffer has by now.
    assert_eq!(save(&inside), shown(&["db", "schema.sql"]));
    assert_eq!(save(&home.join("notes.txt")), shown(&["~", "notes.txt"]));
    let outside = dir.path().join("other.txt");
    let full = format!("written {} (1 bytes)", outside.display());
    assert_eq!(save(&outside), full);
    #[cfg(unix)]
    {
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&project, &link).expect("link");
        assert_eq!(save(&link.join("a.txt")), shown(&["a.txt"]));
    }
}

#[test]
fn write_to_own_path_keeps_the_conflict_check() {
    let dir = TempDir::new("save-own");
    let path = dir.path().join("own.txt");
    fs::write(&path, "one\n").expect("write");
    let mut ws = Workspace::new();
    ws.open_file(&path).expect("opens");
    feed(&mut ws, "ix<esc>");
    fs::write(&path, "changed elsewhere\n").expect("write");
    set_mtime(&path, SystemTime::now() + Duration::from_secs(30));

    // Another spelling of the same file still goes through the check.
    let spelled = dir.path().join(".").join("own.txt");
    let out = feed(&mut ws, &format!(":w {}<ret>", spelled.display()));
    assert!(
        matches!(out.last(), Some(CommandOutcome::Failed(m)) if m.contains("changed on disk")),
        "{out:?}"
    );
    assert_eq!(
        fs::read_to_string(&path).expect("read"),
        "changed elsewhere\n"
    );
    let out = feed(&mut ws, &format!(":w! {}<ret>", spelled.display()));
    assert_eq!(out.last(), Some(&CommandOutcome::Handled));
    assert_eq!(fs::read_to_string(&path).expect("read"), "xone\n");
}

#[test]
fn pathless_scratch_buffer_refuses_plain_write() {
    let dir = TempDir::new("scratch");
    let mut ws = Workspace::new();
    ws.open_scratch("sample.rs", "fn main() {}\n", zeile_core::LanguageId::Rust);
    assert_eq!(
        ws.active_buffer().map(zeile_core::BufferKind::title),
        Some("sample.rs".to_owned())
    );
    feed(&mut ws, "ix<esc>");
    let out = feed(&mut ws, ":w<ret>");
    assert!(
        matches!(out.last(), Some(CommandOutcome::Failed(m)) if m.contains("No file path")),
        "{out:?}"
    );
    assert!(
        !std::env::current_dir()
            .expect("cwd")
            .join("sample.rs")
            .exists(),
        "nothing was written to the current directory"
    );
    let target = dir.path().join("saved.rs");
    let out = feed(&mut ws, &format!(":w {}<ret>", target.display()));
    assert_eq!(out.last(), Some(&CommandOutcome::Handled));
    assert_eq!(
        fs::read_to_string(&target).expect("read"),
        "xfn main() {}\n"
    );
    assert_eq!(
        ws.active_buffer().map(zeile_core::BufferKind::title),
        Some("saved.rs".to_owned())
    );
}

#[test]
fn buffer_close_protects_unsaved_changes() {
    let mut ws = Workspace::new();
    let id = ws.open_scratch("notes.md", "hello\n", zeile_core::LanguageId::Markdown);
    feed(&mut ws, "ix<esc>");
    let out = feed(&mut ws, ":bc<ret>");
    assert!(
        matches!(out.last(), Some(CommandOutcome::Failed(m)) if m.contains("unsaved changes")),
        "{out:?}"
    );
    assert!(ws.buffer(id).is_some(), "the dirty buffer stays open");
    assert_eq!(
        ws.execute_command(zeile_core::CommandId::CloseBuffer),
        CommandOutcome::Failed("Buffer has unsaved changes (use :bc! to force close)".into())
    );

    let out = feed(&mut ws, ":bc!<ret>");
    assert_eq!(out.last(), Some(&CommandOutcome::Handled));
    assert!(ws.buffer(id).is_none(), "force close discards the buffer");

    // A clean buffer closes with plain :bc and via the command id.
    let clean = ws.open_scratch("clean.md", "ok\n", zeile_core::LanguageId::Markdown);
    let out = feed(&mut ws, ":bclose<ret>");
    assert_eq!(out.last(), Some(&CommandOutcome::Handled));
    assert!(ws.buffer(clean).is_none());
    let dirty = ws.open_scratch("dirty.md", "ok\n", zeile_core::LanguageId::Markdown);
    feed(&mut ws, "iy<esc>");
    assert_eq!(
        ws.execute_command(zeile_core::CommandId::CloseBufferForce),
        CommandOutcome::Handled
    );
    assert!(ws.buffer(dirty).is_none());
}
