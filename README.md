# CopyIndex

File copy for Windows that proves the copy is correct. CopyIndex indexes the source, copies in parallel while hashing, then reads the destination back and compares every file against the source with BLAKE3.

![CopyIndex: select files and folders, pick a destination](assets/screenshot.png)

| Copy and verify | Result |
| --- | --- |
| ![One square per file: waiting, in progress, copied, verified](assets/screenshot-progress.png) | ![All files copied and verified, hashes match](assets/screenshot-result.png) |

## How it works

1. **Index.** Walks the source and records every file and its size. A folder that cannot be read is reported and skipped; the rest is still copied.
2. **Space check.** Stops before copying if the destination is too small.
3. **Copy.** Several files at a time. The BLAKE3 hash is computed from the same read, so the source is read only once. A file that fails halfway is deleted, so no half-written file is left under its real name.
4. **Verify.** Indexes the destination, reads every copied file back from the disk (not from the Windows cache) and compares sizes and hashes.

The number of parallel transfers and the buffer size are picked from the CPU and the installed RAM unless set by hand.

The report counts every file in one of these states: verified, copied but not verified, could not be copied, mismatch (missing, wrong size or wrong content in the destination). Problems are grouped by cause, for example all files locked by another program. Files that were already in the destination are listed separately and are not treated as errors.

Files in use by Windows or another program (for example `NTUSER.DAT` or a browser profile while the browser runs) cannot be copied; they show up as "could not be copied" with the reason.

## Logs

Every run writes a folder to `Desktop\CopyIndex\<date time> copy` (or `verify`):

| File | Contents |
| --- | --- |
| `summary.txt` | Sources, destination, result, counts, problems by cause |
| `index.tsv` | Every source file: size, BLAKE3 hash (`-` if not copied), path |
| `hashes.b3` | The hashes in `b3sum` format: run `b3sum --check hashes.b3` in the destination folder |
| `problems.txt` | Every problem, one per line, and files found only in the destination |

**Copy only what is missing** (`--resume`) continues an earlier copy into the same destination. CopyIndex indexes the sources and the destination. A file that is already in the destination with the same size is not copied again, but its source is hashed. Missing files and files with a different size are copied. At the end the whole destination is indexed and every file is compared by size and BLAKE3 hash, including the files that were skipped.

**Access denied.** Before anything is copied, CopyIndex checks that every file and folder can be read. If Windows refuses access to some of them, nothing is copied and the app lists them, with **Restart as administrator** and **Copy without them**. Run as administrator, CopyIndex reads files with backup rights, like `robocopy /B`, so it can copy files whose permissions lock out even administrators. Windows does not allow dragging files from Explorer into an app running as administrator, so select them in the app instead.

**Verify again** reads the destination again and compares it with the hashes of a run, so a copy can be checked days later. In the app, use **Verify again** after a run, or **Check an earlier copy from its log folder**.

## Destinations

| Destination | Format |
| --- | --- |
| Local disk, partition, USB drive | `E:\Backup` |
| SMB share | `\\nas\backup` |
| SFTP / SSH | `sftp://user@host:22/srv/backup?key=C:\Users\me\.ssh\id_ed25519` |
| FTP | `ftp://user:password@host/backup` |

SFTP without a password or key uses ssh-agent.

## Install

Download `CopyIndex-setup.exe` from [Releases](../../releases/latest). It installs for the current user and does not need administrator rights. The installer adds CopyIndex to the Start menu and to Explorer's **Send to** menu, and can optionally add the command-line tool to `PATH`.

Running the installer again offers update, repair and uninstall. The installed app checks GitHub for new releases and can update itself.

For a portable setup, download `copyindex-gui.exe` and `copyindex.exe` from the same release. They run without installation.

## Usage

### Desktop app

Run `copyindex-gui.exe`, select files and folders, choose a destination and press **Copy**.

While it runs, a window shows one square per file: waiting, in progress, copied, verified, could not be copied, mismatch. Hover a square to see the file and its error. When it finishes, the window shows the result, the log folder and **Verify again**. **Minimize** (or Esc) shrinks the window into the side panel; **Show files** opens it again.

| Input | Action |
| --- | --- |
| Click | Select a file or folder |
| Double-click | Open a folder |
| Backspace | Up one folder |
| F5 | Refresh |

New drives, including BitLocker drives after unlocking, appear in the list automatically.

### Command line

```
copyindex <SOURCE>... <DEST> [-j THREADS] [--no-verify] [--resume] [--skip-denied]
copyindex --verify <LOG FOLDER> <DEST> [-j THREADS]
```

```
copyindex C:\Data D:\Photos E:\Backup
copyindex C:\Data \\nas\backup -j 8
copyindex C:\Data E:\Backup --resume
copyindex C:\Data sftp://user@host/srv/backup?key=C:\Users\me\.ssh\id_ed25519
copyindex --verify "%USERPROFILE%\Desktop\CopyIndex\2026-12-17 14-30-05 copy" E:\Backup
```

A source folder `C:\Data` is copied to `<DEST>\Data`. If some sources cannot be read, nothing is copied: run it from an administrator terminal, or add `--skip-denied` to copy the rest and list them as problems. Exit codes: `0` success, `1` verification found problems, `2` error, `3` access denied.

## Building from source

Requirements: Rust (2024 edition) and the Windows SDK.

```
cargo build --release
```

The installer is built with [Inno Setup 6](https://jrsoftware.org/isinfo.php):

```
iscc /DMyVersion=X.Y.Z installer\copyindex.iss
```

Releases are built by GitHub Actions. Bump `version` in `Cargo.toml` and push a `vX.Y.Z` tag.

## License

Copyright © Oppai Hacker. Licensed under [CC BY-NC-SA 4.0](LICENSE).

- You may use, modify and share CopyIndex, and publish your own versions.
- You must credit the original author and link to this repository.
- Your versions must be released under the same license, with source available.
- You may not sell it or make money from it, including any modified version.

Additional permission: companies and other organizations may use CopyIndex internally, for example to copy and verify their own files. This does not allow selling CopyIndex, charging for it, or offering it as a paid service.
