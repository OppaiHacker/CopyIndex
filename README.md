# CopyIndex

File copy for Windows that proves the copy is correct. CopyIndex indexes the source, copies in parallel while hashing, then reads the destination back and compares every file against the source with BLAKE3.

![CopyIndex](assets/screenshot.png)

## How it works

1. **Index.** Walks the source and records every file and its size.
2. **Space check.** Stops before copying if the destination is too small.
3. **Copy.** Several files at a time. The BLAKE3 hash is computed from the same read, so the source is read only once.
4. **Verify.** Indexes the destination, reads every copied file back and compares sizes and hashes.

The report lists missing files, size mismatches, hash mismatches and copy errors. Files that were already in the destination are listed separately and are not treated as errors.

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

| Input | Action |
| --- | --- |
| Click | Select a file or folder |
| Double-click | Open a folder |
| Backspace | Up one folder |
| F5 | Refresh |

New drives, including BitLocker drives after unlocking, appear in the list automatically.

### Command line

```
copyindex <SOURCE>... <DEST> [-j THREADS] [--no-verify]
```

```
copyindex C:\Data D:\Photos E:\Backup
copyindex C:\Data \\nas\backup -j 8
copyindex C:\Data sftp://user@host/srv/backup?key=C:\Users\me\.ssh\id_ed25519
```

A source folder `C:\Data` is copied to `<DEST>\Data`. Exit codes: `0` success, `1` verification found problems, `2` error.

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
