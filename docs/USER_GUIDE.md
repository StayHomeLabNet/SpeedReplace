# SpeedReplace v1.2.0 User Guide

[English](USER_GUIDE.md) | [日本語](USER_GUIDE.ja.md)

The interface starts in English. Use the language selector in the application
header to switch between English and Japanese. The selection is retained on
the device. Select **Manual** in the header at any time to open this guide in
your browser.

## Safe replacement workflow

1. Add files or folders using the picker buttons, or drop them onto the window.
2. Enter the search and replacement text.
3. Select **Scan & Preview** (`検索・プレビュー`).
4. Inspect the changed-file count and expand files to review individual diff
   hunks.
5. Deselect any file or individual hunk that should remain unchanged.
6. Select **Replace**. SpeedReplace verifies and stores every original before
   changing the destination.

If a file changes after preview, or if a file or parent directory is replaced
with a symbolic link, SpeedReplace reports a conflict and does not overwrite it.
Any file write failure is surfaced both in an alert banner and in **History &
Undo**.

## Simple vs. Advanced mode

- **Simple mode** runs a single literal, case-sensitive rule with automatic
  encoding detection and standard folder exclusions, ignoring hidden Advanced
  settings so single-rule edits behave predictably.
- **Advanced mode** adds:
  - multiple ordered and individually enabled rules with live rule validation
    (warning when rules do not change text or feed into later rules);
  - literal or regular-expression mode;
  - case-sensitive and whole-word matching;
  - separate **Multiline (`^`/`$`)** and **Dot matches newline** toggles for
    regular expressions (by default `.` stays within a single line);
  - relative include and exclude glob patterns;
  - recursive discovery and a maximum file-size limit (with automatic output
    expansion protection against chained-rule memory exhaustion);
  - reusable rule presets;
  - automatic detection or a manual default/per-file encoding override;
  - configurable retention count for verified backup operations.

Regular-expression replacements accept Rust `regex` capture references such as
`$1` and `${name}`. Rules run from top to bottom, and each rule receives the
output of the previous rule.

## Encodings and line endings

SpeedReplace detects and preserves:

- UTF-8, including BOM;
- UTF-16 LE/BE with BOM;
- Shift_JIS / CP932;
- EUC-JP;
- ISO-2022-JP when detected by the encoding engine;
- Windows-1252.

Every decoded file must pass an exact round trip before it is considered safe.
Replacement text that cannot be represented in the original encoding is not
written. LF, CRLF, CR, and mixed line endings are reported and preserved—even
when applying individual diff hunks.

## Progress, cancellation, and crash recovery

Scanning and applying display completed and total file counts plus the current
path. **Cancel** stops safely before the next file. During apply, files already
completed remain safely changed with backup manifests; **History & Undo** can
restore them. A file is never interrupted midway through its atomic replacement.

Each file is recorded as pending before SpeedReplace starts its write. If the
application or computer exits unexpectedly, SpeedReplace reconciles unfinished
operations on the next start by comparing the target and its canonical parent
directory against the recorded source and result hashes.

## Undo and private backup storage

Open **History & Undo** (`履歴・Undo`) and choose an operation. SpeedReplace
checks every current file and its parent directory against the state recorded
immediately after replacement. Unchanged files can be restored safely, while
externally modified files are reported as conflicts and skipped.

Backups and manifests are stored in the operating system's application-data
directory outside the target tree, with private `0700` directory and `0600`
file permissions enforced on Unix and macOS.

## In-app updates

Select the **`v1.2.0`** version button in the header (or the notification
banner when a new release is detected) to open **Software Updates**:

- **Automatic or manual checks**: SpeedReplace checks official GitHub Releases
  using ETag caching so repeated checks stay lightweight. You can configure
  startup checks, check intervals (`Startup only`, `1h`, `6h`, `12h`, `24h`),
  background pre-downloading, notification style, and skipped versions.
- **SHA-256 verified downloads**: Downloaded installers are verified against
  the release digest or `SHA256SUMS.txt` before installation. Mismatched files
  are deleted automatically.
- **Install now or on exit**:
  - **macOS**: Extracts `.app.tar.gz` safely (after checking archive paths),
    replaces `SpeedReplace.app` atomically, and relaunches—or opens `.dmg`.
  - **Windows**: Launches the NSIS (`.exe`) or MSI installer and optionally
    closes the running app, or schedules installation on exit.
  - **Linux**: Replaces a writable `AppImage` atomically and relaunches, or
    opens `.deb` / package files.
- **All release binaries**: Expand **All release binaries** inside the update
  dialog to download platform installers, standalone CLI binaries, or copy
  release asset URLs directly.

## Command-line interface

The `speedreplace` binary provides `scan`, `replace`, `history`, and `undo`
commands:

```bash
speedreplace scan ./src --search old --replacement new
speedreplace replace ./src --search old --replacement new --retain 20
speedreplace history --backup-dir .speedreplace
speedreplace undo <operation-id> --backup-dir .speedreplace
```

- `scan` never writes target files.
- `replace` and `undo` normalize relative paths so `undo` remains safe across
  working directories, report changed/restored, conflict, and failed counts, and
  exit with a non-zero status code when any conflict or write failure occurs.
- Regular-expression flags include `--regex`, `--ignore-case`, `--no-multiline`,
  and `--dot-matches-new-line`. Use `--rules` for ordered JSON rules and
  `--json` for structured automation output.

## Symbolic links

SpeedReplace skips symbolic-link targets and parent directories and does not
follow directory links. If a file or its parent directory is replaced with a
symbolic link after preview, applying or undoing the operation reports a
conflict instead of modifying the link or its target.
