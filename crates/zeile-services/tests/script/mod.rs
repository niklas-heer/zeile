//! Shell scripts that stand in for other programs in tests. The unit tests of
//! this crate and of `zeile-app` include this file too.

use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

/// Write a script that the test can run right away.
///
/// A child process writes the file. If the test wrote it, a process started by
/// another test at that moment would inherit the open file, and Linux refuses
/// to run a file that is open for writing ("Text file busy").
pub fn write_script(path: &Path, text: &str) {
    let mut writer = Command::new("/bin/sh")
        .args(["-c", r#"cat > "$0" && chmod 700 "$0""#])
        .arg(path)
        .stdin(Stdio::piped())
        .spawn()
        .expect("start sh");
    let mut input = writer.stdin.take().expect("stdin");
    input.write_all(text.as_bytes()).expect("write script");
    drop(input);
    assert!(writer.wait().expect("wait for sh").success(), "{path:?}");
}
