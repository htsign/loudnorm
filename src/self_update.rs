//! Replacing the app with a downloaded release: checking the download and taking the app out of the archive.

use std::collections::BTreeSet;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::{Cursor, ErrorKind, Read, Write};
use std::path::{Component, Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail};
use sha2::{Digest, Sha256};

/// The archive format of a release file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ArchiveKind {
    Zip,
    TarGz,
}

/// What the item to extract is: a file, or a directory with everything under it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ItemKind {
    File,
    Dir,
}

/// The format of a release file from its name (`.zip` or `.tar.gz`); `None` for anything else.
pub fn archive_kind(name: &str) -> Option<ArchiveKind> {
    if name.ends_with(".zip") {
        Some(ArchiveKind::Zip)
    } else if name.ends_with(".tar.gz") {
        Some(ArchiveKind::TarGz)
    } else {
        None
    }
}

/// Fails unless the SHA-256 of `data` is `expected`.
pub fn verify_sha256(data: &[u8], expected: &[u8; 32]) -> Result<()> {
    if Sha256::digest(data).as_slice() != expected.as_slice() {
        bail!("ダウンロードしたファイルのハッシュ（SHA-256）が一致しません");
    }
    Ok(())
}

/// Extracts `<top>/<item>` from the archive into `dest`, and returns `dest/<item>`. The item is a file or a directory
/// with everything under it, as `item_kind` says. Entries elsewhere in the archive are ignored.
///
/// Fails, writing nothing, when the archive has no such item, when the item is not of `item_kind`, when `dest/<item>`
/// already exists, or when something under the item is not a plain file or folder: a link, a path given twice or as
/// both a file and a folder, or a path with a part that is not an ordinary name (`..`, `.`, a root or drive prefix, an
/// empty part, one containing `\` or a NUL, or, in a tar.gz, one that is not UTF-8; a zip's names are decoded as UTF-8
/// where the bytes are valid UTF-8 and as CP437 otherwise, so they never fail that way). A zip is also refused when any
/// two of its entries, under the item or not, have the same name bytes: its reader keeps only one of them, so the
/// repeat cannot be told apart later.
/// If writing fails, what was written is removed again.
///
/// Files get mode 0o755 if the archive marks them executable and 0o644 otherwise (Unix only).
pub fn extract_item(data: &[u8], kind: ArchiveKind, top: &str, item: &str, item_kind: ItemKind, dest: &Path) -> Result<PathBuf> {
    let target = dest.join(item);
    ensure_absent(&target)?;
    let found = match kind {
        ArchiveKind::Zip => collect_zip(data, top, item)?,
        ArchiveKind::TarGz => collect_tar_gz(data, top, item)?,
    };
    if found.is_empty() {
        bail!("アーカイブに {top}/{item} がありません");
    }
    check_item_kind(&found, item_kind, top, item)?;
    check_layout(&found, top, item)?;
    install(&found, item, dest, &target)?;
    Ok(target)
}

/// Fails unless nothing is at `target`, not even a link that points nowhere. Failing to look is a failure too, rather
/// than a sign that nothing is there.
fn ensure_absent(target: &Path) -> Result<()> {
    match fs::symlink_metadata(target) {
        Ok(_) => bail!("展開先に既にあります: {}", target.display()),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e).with_context(|| format!("展開先を確かめられません: {}", target.display())),
    }
}

/// An entry at or under the item, with its path below the item.
struct Found {
    rel: Vec<String>,
    content: Content,
}

enum Content {
    Dir,
    File { data: Vec<u8>, executable: bool },
}

/// The parts of `path` below `<top>/<item>`; `None` when the entry is elsewhere in the archive. Fails on a part that
/// is not an ordinary name.
///
/// The path is taken as it stands in the archive, not through `enclosed_name` and the like, which would quietly drop
/// a `..` and so hide it from this check.
fn parts_below_item(path: &[u8], is_dir: bool, top: &str, item: &str) -> Result<Option<Vec<String>>> {
    let mut parts: Vec<&[u8]> = path.split(|&b| b == b'/').collect();
    if is_dir && parts.last().is_some_and(|p| p.is_empty()) {
        parts.pop();
    }
    let [first, second, rest @ ..] = parts.as_slice() else {
        return Ok(None);
    };
    if *first != top.as_bytes() || *second != item.as_bytes() {
        return Ok(None);
    }
    rest.iter().map(|part| ordinary_name(part, path)).collect::<Result<Vec<_>>>().map(Some)
}

fn ordinary_name(part: &[u8], path: &[u8]) -> Result<String> {
    let name = std::str::from_utf8(part).ok();
    let ordinary = name.is_some_and(|name| {
        // `\` separates parts on Windows, where it would let `dest.join` leave the folder. A NUL cannot be in a file
        // name, and would only fail once writing has begun.
        if name.contains(['\\', '\0']) {
            return false;
        }
        let mut components = Path::new(name).components();
        matches!((components.next(), components.next()), (Some(Component::Normal(_)), None))
    });
    match name {
        Some(name) if ordinary => Ok(name.to_owned()),
        _ => bail!("アーカイブ内のパスが不正です: {}", String::from_utf8_lossy(path)),
    }
}

fn collect_zip(data: &[u8], top: &str, item: &str) -> Result<Vec<Found>> {
    let mut archive = zip::ZipArchive::new(Cursor::new(data)).context("zip を開けません")?;
    // The zip crate keeps one entry per name and lets a later one replace an earlier one, so a repeat has to be caught
    // here, before the entries are read. It is not told where, so the whole archive is refused, not just the item.
    if archive.has_duplicate_names() {
        bail!("アーカイブに同じパスの項目が複数あります");
    }
    let mut found = Vec::new();
    for i in 0..archive.len() {
        // Entries are told apart by name before any is opened: one outside the item may be one that cannot be opened.
        let name = archive.name_for_index(i).ok_or_else(|| anyhow!("zip の項目を読めません"))?;
        let name = name.context("zip の項目を読めません")?.into_owned();
        let Some(rel) = parts_below_item(name.as_bytes(), name.ends_with('/'), top, item)? else {
            continue;
        };
        let mut file = archive.by_index(i).with_context(|| format!("zip の項目を読めません: {name}"))?;
        if file.is_symlink() {
            bail!("シンボリックリンクは展開できません: {name}");
        }
        let content = if file.is_dir() {
            Content::Dir
        } else {
            let executable = file.unix_mode().is_some_and(|mode| mode & 0o111 != 0);
            let mut data = Vec::new();
            file.read_to_end(&mut data).with_context(|| format!("zip の項目を読めません: {name}"))?;
            Content::File { data, executable }
        };
        found.push(Found { rel, content });
    }
    Ok(found)
}

fn collect_tar_gz(data: &[u8], top: &str, item: &str) -> Result<Vec<Found>> {
    let mut archive = tar::Archive::new(flate2::read::GzDecoder::new(data));
    let mut found = Vec::new();
    for entry in archive.entries().context("tar.gz を開けません")? {
        let mut entry = entry.context("tar.gz の項目を読めません")?;
        let entry_type = entry.header().entry_type();
        let path = entry.path_bytes().into_owned();
        let Some(rel) = parts_below_item(&path, entry_type.is_dir(), top, item)? else {
            continue;
        };
        let content = if entry_type.is_dir() {
            Content::Dir
        } else if entry_type.is_file() {
            let executable = entry.header().mode().is_ok_and(|mode| mode & 0o111 != 0);
            let mut data = Vec::new();
            entry.read_to_end(&mut data).with_context(|| format!("tar.gz の項目を読めません: {}", String::from_utf8_lossy(&path)))?;
            Content::File { data, executable }
        } else {
            bail!("ファイルでもフォルダでもない項目は展開できません: {}", String::from_utf8_lossy(&path));
        };
        found.push(Found { rel, content });
    }
    Ok(found)
}

/// Fails unless the item is what `item_kind` says: the entry for the item itself is a file, or it is not.
fn check_item_kind(found: &[Found], item_kind: ItemKind, top: &str, item: &str) -> Result<()> {
    let is_file = found.iter().any(|f| f.rel.is_empty() && matches!(f.content, Content::File { .. }));
    match item_kind {
        ItemKind::Dir if is_file => bail!("アーカイブの {top}/{item} はフォルダではありません"),
        ItemKind::File if !is_file => bail!("アーカイブの {top}/{item} はファイルではありません"),
        _ => Ok(()),
    }
}

/// The path of an entry as it is in the archive, from the path `rel` below the item.
fn archive_path(top: &str, item: &str, rel: &[String]) -> String {
    let mut path = format!("{top}/{item}");
    for part in rel {
        path.push('/');
        path.push_str(part);
    }
    path
}

/// Fails on entries that cannot all be written: a path given twice as a file, or as both a file and a folder.
fn check_layout(found: &[Found], top: &str, item: &str) -> Result<()> {
    let mut files = BTreeSet::new();
    let mut dirs = BTreeSet::new();
    for f in found {
        for n in 0..f.rel.len() {
            dirs.insert(&f.rel[..n]);
        }
        match f.content {
            Content::Dir => {
                dirs.insert(&f.rel[..]);
            }
            Content::File { .. } => {
                if !files.insert(&f.rel[..]) {
                    bail!("アーカイブに同じパスの項目が複数あります: {}", archive_path(top, item, &f.rel));
                }
            }
        }
    }
    match files.iter().find(|path| dirs.contains(**path)) {
        Some(path) => Err(anyhow!("アーカイブでファイルとフォルダのパスが重なっています: {}", archive_path(top, item, path))),
        None => Ok(()),
    }
}

/// Writes `found` as `dest/<item>`. It is written under a new folder in `dest` whose name starts with `.` and moved
/// into place last, so that a failure along the way leaves nothing in `dest` that would make the next try fail on
/// "already exists". (The folder is only hidden where a leading `.` hides it: not on Windows.)
fn install(found: &[Found], item: &str, dest: &Path, target: &Path) -> Result<()> {
    // Removes the folder on every way out, a panic in `write_found` included. After a move the folder is empty; after a
    // failure it holds what was written. If removing it fails there is nothing more to do, and the error to report is
    // the one returned.
    let staging = Staging(create_staging_dir(dest, item)?);
    let written = staging.0.join(item);
    write_found(found, &written)?;
    // The look just below and the move are not one step: something that appears at `target` in between is replaced when
    // the item is a file and a file appears there (Unix and Windows), or when the item is a folder and an empty folder
    // appears there (Unix only). That is accepted: whoever can write into `dest` can rewrite the app itself, so the
    // window gives them nothing more.
    ensure_absent(target)?;
    rename_with_retry(&written, target).with_context(|| format!("展開したものを移せません: {}", target.display()))
}

/// A folder made for writing into, removed with everything in it when dropped.
struct Staging(PathBuf);

impl Drop for Staging {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// The name of the folder `create_staging_dir` tries as number `n` for `item` in the process `pid`.
fn staging_name(item: &str, pid: u32, n: u32) -> String {
    format!(".{item}.partial-{pid}-{n}")
}

/// Creates a new empty folder in `dest`, one that did not exist before.
fn create_staging_dir(dest: &Path, item: &str) -> Result<PathBuf> {
    let pid = std::process::id();
    for n in 0..100 {
        let staging = dest.join(staging_name(item, pid, n));
        match fs::create_dir(&staging) {
            Ok(()) => return Ok(staging),
            Err(e) if e.kind() == ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e).with_context(|| format!("展開用のフォルダを作れません: {}", staging.display())),
        }
    }
    bail!("展開用のフォルダを作れません: {}", dest.display())
}

fn write_found(found: &[Found], root: &Path) -> Result<()> {
    for f in found {
        let mut path = root.to_path_buf();
        path.extend(&f.rel);
        match &f.content {
            Content::Dir => fs::create_dir_all(&path).with_context(|| format!("フォルダを作れません: {}", path.display()))?,
            Content::File { data, executable } => {
                if let Some(parent) = path.parent() {
                    fs::create_dir_all(parent).with_context(|| format!("フォルダを作れません: {}", parent.display()))?;
                }
                write_file(&path, data, *executable).with_context(|| format!("ファイルを書き込めません: {}", path.display()))?;
            }
        }
    }
    Ok(())
}

/// Writes a new file and flushes it to the disk, so that the file is complete before it is put in the app's place.
fn write_file(path: &Path, data: &[u8], executable: bool) -> std::io::Result<()> {
    let mut file = fs::OpenOptions::new().write(true).create_new(true).open(path)?;
    file.write_all(data)?;
    set_executable_bit(&file, executable)?;
    file.sync_all()
}

#[cfg(unix)]
fn set_executable_bit(file: &fs::File, executable: bool) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;

    file.set_permissions(fs::Permissions::from_mode(if executable { 0o755 } else { 0o644 }))
}

#[cfg(not(unix))]
fn set_executable_bit(_file: &fs::File, _executable: bool) -> std::io::Result<()> {
    Ok(())
}

/// The OS the app was built for, which decides what an update replaces.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Os {
    Windows,
    Linux,
    Mac,
}

/// What the update replaces, and which item of the release archive replaces it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Target {
    pub path: PathBuf,
    pub item: &'static str,
    pub kind: ItemKind,
}

/// The installed app to replace: on Windows the running exe, on Linux the AppImage it runs from, on macOS the `.app`
/// bundle holding the running exe. `Err` (with a message for the user) when the app cannot update itself.
///
/// `appimage` and `appdir` are the values of `APPIMAGE` and `APPDIR`, used on Linux only. `appdir` is compared with
/// `current_exe` as given, so a caller that wants to allow an `APPDIR` spelled through a symlink calls again with the
/// canonicalized `APPDIR` when this fails.
pub fn resolve_target(os: Os, current_exe: &Path, appimage: Option<&OsStr>, appdir: Option<&OsStr>) -> Result<Target> {
    match os {
        Os::Windows => Ok(Target { path: current_exe.to_path_buf(), item: "loudnorm.exe", kind: ItemKind::File }),
        Os::Linux => {
            let path = crate::ffmpeg::appimage_path(appimage, appdir, current_exe)
                .ok_or_else(|| anyhow!("AppImage から起動していないため、自動で更新できません"))?;
            Ok(Target { path: path.to_path_buf(), item: "loudnorm.AppImage", kind: ItemKind::File })
        }
        Os::Mac => {
            let bundle = app_bundle_of(current_exe).ok_or_else(|| anyhow!("アプリ（.app）の中から起動していないため、自動で更新できません"))?;
            // A quarantined app run from where it was downloaded is copied to a read-only place by macOS, so replacing it
            // would change nothing the next start sees.
            if bundle.components().any(|c| c == Component::Normal(OsStr::new("AppTranslocation"))) {
                bail!("アプリを「アプリケーション」フォルダなどへ移してから起動し直してください。この場所では自動で更新できません");
            }
            Ok(Target { path: bundle.to_path_buf(), item: "loudnorm.app", kind: ItemKind::Dir })
        }
    }
}

/// What to start to run the app that replaced `target`: the replaced file itself, except on macOS, where it is the
/// executable inside the `.app` bundle, and on Windows, where it is the exe as the app was started (`target.path` is
/// resolved to the `\\?\` form, which the new process would take for its own path and show to the user).
fn launch_path(env: &Env, target: &Target) -> PathBuf {
    match env.os {
        Os::Windows => env.current_exe_unresolved.to_path_buf(),
        Os::Linux => target.path.clone(),
        Os::Mac => target.path.join("Contents").join("MacOS").join(MAC_EXECUTABLE),
    }
}

/// The program and arguments to start the app that replaced `target` (the program is `launch_path`). On Linux, when the
/// running AppImage was extracted instead of mounted (`--appimage-extract-and-run`, for a machine without FUSE), the
/// new one must be extracted as well; the AppImage runtime removes that argument before it starts the app, so the app
/// finds out from `APPDIR`, which the runtime sets to `<temp>/appimage_extracted_<hash>` (a mount is `<temp>/.mount_*`).
pub fn launch_command(env: &Env, target: &Target) -> (PathBuf, Vec<OsString>) {
    let extracted = env.os == Os::Linux
        && env.appdir.and_then(|dir| Path::new(dir).file_name()).is_some_and(|name| name.as_encoded_bytes().starts_with(b"appimage_extracted_"));
    let args = if extracted { vec![OsString::from("--appimage-extract-and-run")] } else { Vec::new() };
    (launch_path(env, target), args)
}

/// `CFBundleExecutable` in `packaging/macos/Info.plist`.
const MAC_EXECUTABLE: &str = "loudnorm";

/// `text` without the `\\?\` that Windows puts before a path (`\\?\UNC\` becomes `\\`), for showing it to the user.
pub fn without_verbatim_prefix(text: &str) -> String {
    text.replace(r"\\?\UNC\", r"\\").replace(r"\\?\", "")
}

/// The `.app` folder when `exe` is `<name>.app/Contents/MacOS/<exe>`.
fn app_bundle_of(exe: &Path) -> Option<&Path> {
    let macos = exe.parent()?;
    let contents = macos.parent()?;
    let bundle = contents.parent()?;
    let is_named = |path: &Path, name: &str| path.file_name().is_some_and(|n| n == name);
    (is_named(macos, "MacOS") && is_named(contents, "Contents") && bundle.extension().is_some_and(|e| e == "app")).then_some(bundle)
}

/// Moves the installed app at `target` aside to `backup_path(target)`, moves `new` into its place, and returns the
/// backup's path. When the second move fails the backup is moved back, so `target` is left as it was.
///
/// A backup left by an earlier update is removed first. If it cannot be removed (on Windows an exe that is still running
/// cannot be), it is moved to another name next to `target`, `.<name>.old-<pid>-<n>`, which `remove_backup` removes later;
/// if that fails too, this fails and `target` is untouched.
///
/// `new` must be on the same file system as `target`: extract it into a new folder inside `target`'s folder, not into that
/// folder itself, where the item's name is usually `target`'s and `extract_item` would fail on it already being there.
/// `target` must exist.
pub fn swap_into_place(new: &Path, target: &Path) -> Result<PathBuf> {
    swap_into_place_with(new, target, remove_path, rename_with_retry)
}

/// `swap_into_place` with the ways a path is removed and renamed given, so that a failure of either can be made to happen.
fn swap_into_place_with(
    new: &Path,
    target: &Path,
    remove: impl Fn(&Path) -> std::io::Result<()>,
    rename: impl Fn(&Path, &Path) -> std::io::Result<()>,
) -> Result<PathBuf> {
    let backup = backup_path(target);
    free_backup_name(target, &backup, remove, &rename)?;
    rename(target, &backup).with_context(|| format!("今の版を退避できません: {}", target.display())).map_err(with_write_hint)?;
    if let Err(e) = rename(new, target) {
        let message = format!("新しい版を置けません: {}", target.display());
        if let Err(restore) = rename(&backup, target) {
            bail!("{message}: {e}。さらに元の版も戻せません（{} にあります）: {restore}", backup.display());
        }
        return Err(e).context(message);
    }
    Ok(backup)
}

/// Puts a way out in front of `error` when it comes from `PermissionDenied`: the folder the app is in cannot be written to
/// (for example `Program Files` on Windows), and the app cannot replace itself there.
fn with_write_hint(error: anyhow::Error) -> anyhow::Error {
    if error.downcast_ref::<std::io::Error>().is_some_and(|e| e.kind() == ErrorKind::PermissionDenied) {
        error.context("アプリのあるフォルダに書き込めません。書き込める場所に置いてから更新してください")
    } else {
        error
    }
}

/// `fs::rename`. On Windows it is tried again, up to a few times, when it fails because another process (a virus scanner,
/// say) has the file open for a moment right after it was written. Elsewhere it is tried once.
fn rename_with_retry(from: &Path, to: &Path) -> std::io::Result<()> {
    if cfg!(windows) { retry_rename(from, to, |from, to| fs::rename(from, to), std::thread::sleep) } else { fs::rename(from, to) }
}

/// Renames with `rename`, trying again after `sleep`ing 250 ms when it fails with `PermissionDenied` or with the Windows
/// error "sharing violation" (32), up to 5 tries in all. The last error is returned when the tries run out, and any other
/// error at once. `rename` and `sleep` are given so that the tries can be made without a file being held open or any
/// time passing.
fn retry_rename(
    from: &Path,
    to: &Path,
    rename: impl Fn(&Path, &Path) -> std::io::Result<()>,
    sleep: impl Fn(std::time::Duration),
) -> std::io::Result<()> {
    const ATTEMPTS: u32 = 5;
    const INTERVAL: std::time::Duration = std::time::Duration::from_millis(250);
    const ERROR_SHARING_VIOLATION: i32 = 32;

    let mut attempt = 1;
    loop {
        match rename(from, to) {
            Err(e) if attempt < ATTEMPTS && (e.kind() == ErrorKind::PermissionDenied || e.raw_os_error() == Some(ERROR_SHARING_VIOLATION)) => {
                attempt += 1;
                sleep(INTERVAL);
            }
            result => return result,
        }
    }
}

/// Where the replaced app is kept until the next start: a name next to `target` that starts with `.` and ends with
/// `.old` (for example `.loudnorm.exe.old`).
pub fn backup_path(target: &Path) -> PathBuf {
    target.with_file_name(backup_name(target))
}

/// The file name of `backup_path(target)`.
fn backup_name(target: &Path) -> OsString {
    let mut name = OsString::from(".");
    name.push(target.file_name().unwrap_or_default());
    name.push(".old");
    name
}

/// How many names `free_backup_name` tries for an earlier backup that cannot be removed.
const BACKUP_ALIAS_TRIES: u32 = 100;

/// Where an earlier backup that cannot be removed is moved to as try number `n` in the process `pid`.
fn backup_alias_path(target: &Path, pid: u32, n: u32) -> PathBuf {
    let mut name = backup_name(target);
    name.push(format!("-{pid}-{n}"));
    target.with_file_name(name)
}

/// Makes `backup`, which is `backup_path(target)`, free to use: removes what an earlier update left there, or, when that
/// cannot be removed, moves it to a name from `backup_alias_path` that nothing is at.
fn free_backup_name(
    target: &Path,
    backup: &Path,
    remove: impl Fn(&Path) -> std::io::Result<()>,
    rename: &impl Fn(&Path, &Path) -> std::io::Result<()>,
) -> Result<()> {
    match fs::symlink_metadata(backup) {
        Ok(_) => {}
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e).with_context(|| format!("前の版の退避先を確かめられません: {}", backup.display())),
    }
    let not_removed = match remove(backup) {
        Ok(()) => return Ok(()),
        // Someone else removed it between the look above and this: it is free all the same.
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
        Err(e) => e,
    };
    let message = || format!("前の版の退避先を消せず、別の名前にも移せません: {}（消せなかった理由: {not_removed}）", backup.display());
    let pid = std::process::id();
    for n in 0..BACKUP_ALIAS_TRIES {
        let alias = backup_alias_path(target, pid, n);
        match fs::symlink_metadata(&alias) {
            Ok(_) => continue,
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Err(e) => return Err(e).with_context(message),
        }
        return rename(backup, &alias).with_context(message);
    }
    bail!(message())
}

/// The folder `path` is in: `.` for a path of a single name.
fn folder_of(path: &Path) -> &Path {
    match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    }
}

/// Removes the backups left by earlier updates (files or folders): `backup_path(target)` and the names that
/// `swap_into_place` moves one to when it cannot remove it (`backup_alias_path`; no other name is touched). One that
/// cannot be removed does not stop the others from being removed; the failures are reported together at the end. Does
/// nothing when there are none.
pub fn remove_backup(target: &Path) -> Result<()> {
    remove_backup_with(target, remove_path)
}

fn remove_backup_with(target: &Path, remove: impl Fn(&Path) -> std::io::Result<()>) -> Result<()> {
    let dir = folder_of(target);
    let name = backup_name(target);
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e).with_context(|| format!("前の版の退避先を探せません: {}", dir.display())),
    };
    let mut failures = Vec::new();
    for entry in entries {
        let entry = match entry {
            Ok(entry) => entry,
            Err(e) => {
                failures.push(format!("前の版の退避先を探せません: {}: {e}", dir.display()));
                continue;
            }
        };
        let file_name = entry.file_name();
        if !is_backup_name(&file_name, &name) {
            continue;
        }
        let path = entry.path();
        if let Err(e) = remove(&path) {
            failures.push(format!("前の版の退避先を消せません: {}: {e}", path.display()));
        }
    }
    if failures.is_empty() { Ok(()) } else { Err(anyhow!(failures.join("\n"))) }
}

/// Whether `file_name` is a backup of the app whose `backup_name` is `name`: that name itself, or that name followed by
/// `-<pid>-<n>` as `backup_alias_path` makes it, with both `<pid>` and `<n>` numbers.
fn is_backup_name(file_name: &OsStr, name: &OsStr) -> bool {
    if file_name == name {
        return true;
    }
    let is_number = |digits: &[u8]| !digits.is_empty() && digits.iter().all(u8::is_ascii_digit);
    let Some(suffix) = file_name.as_encoded_bytes().strip_prefix(name.as_encoded_bytes()).and_then(|rest| rest.strip_prefix(b"-")) else {
        return false;
    };
    let mut numbers = suffix.split(|&b| b == b'-');
    matches!((numbers.next(), numbers.next(), numbers.next()), (Some(pid), Some(n), None) if is_number(pid) && is_number(n))
}

/// Removes a file, a link (not what it points to) or a folder with everything in it.
fn remove_path(path: &Path) -> std::io::Result<()> {
    if fs::symlink_metadata(path)?.is_dir() { fs::remove_dir_all(path) } else { fs::remove_file(path) }
}

/// Where the app runs, as `install_release` needs to know it.
pub struct Env<'a> {
    pub os: Os,
    /// The target triple the app was built for (for example `x86_64-pc-windows-msvc`).
    pub target_triple: &'a str,
    /// The running exe, with symbolic links resolved when that is possible.
    pub current_exe: &'a Path,
    /// The running exe as `std::env::current_exe` gives it, before symbolic links are resolved.
    pub current_exe_unresolved: &'a Path,
    pub appimage: Option<&'a OsStr>,
    pub appdir: Option<&'a OsStr>,
    /// `APPDIR` with symbolic links resolved, tried when `appdir` does not hold the exe.
    pub appdir_resolved: Option<&'a Path>,
    /// The system's temporary folder, with symbolic links resolved when that is possible.
    pub temp_dir: &'a Path,
}

/// The values `Env` borrows, taken from the running process.
pub struct CurrentEnv {
    os: Os,
    current_exe: PathBuf,
    current_exe_unresolved: PathBuf,
    appimage: Option<OsString>,
    appdir: Option<OsString>,
    appdir_resolved: Option<PathBuf>,
    temp_dir: PathBuf,
}

/// Reads where the app runs from the process: the OS it was built for, the running exe (with links resolved when that is
/// possible, so that what is replaced is the real file), `APPIMAGE` and `APPDIR` (on Linux only), and the system's
/// temporary folder. `Err` when this OS has no release file or the exe's place cannot be found.
pub fn current_env() -> Result<CurrentEnv> {
    let os = if cfg!(windows) {
        Os::Windows
    } else if cfg!(target_os = "macos") {
        Os::Mac
    } else if cfg!(target_os = "linux") {
        Os::Linux
    } else {
        bail!("この OS では自動で更新できません");
    };
    let exe = std::env::current_exe().context("実行ファイルの場所を調べられません")?;
    // Resolved to replace the real file and to tell whether it is in the temporary folder. When that fails (on Windows
    // `GetFinalPathNameByHandleW` can fail, on a RAM disk for one) the exe is kept as it is.
    let current_exe = fs::canonicalize(&exe).unwrap_or_else(|_| exe.clone());
    let (appimage, appdir) = if os == Os::Linux { (std::env::var_os("APPIMAGE"), std::env::var_os("APPDIR")) } else { (None, None) };
    let appdir_resolved = resolved_appdir(appdir.as_deref());
    // Resolved the same way as the exe, so that the two are spelled alike (on Windows both get the `\\?\` form) when
    // the exe is checked for being under the temporary folder. A folder that cannot be resolved is kept as it is.
    let temp_dir = std::env::temp_dir();
    let temp_dir = fs::canonicalize(&temp_dir).unwrap_or(temp_dir);
    Ok(CurrentEnv { os, current_exe, current_exe_unresolved: exe, appimage, appdir, appdir_resolved, temp_dir })
}

/// `APPDIR` with symbolic links resolved. `None` when it is not an absolute path, as with the rule for `APPDIR` in
/// `ffmpeg`, or when it cannot be resolved.
fn resolved_appdir(appdir: Option<&OsStr>) -> Option<PathBuf> {
    appdir.filter(|dir| Path::new(dir).is_absolute()).and_then(|dir| fs::canonicalize(dir).ok())
}

impl CurrentEnv {
    /// The values as `install_release` takes them.
    pub fn env(&self) -> Env<'_> {
        Env {
            os: self.os,
            target_triple: env!("LOUDNORM_TARGET"),
            current_exe: &self.current_exe,
            current_exe_unresolved: &self.current_exe_unresolved,
            appimage: self.appimage.as_deref(),
            appdir: self.appdir.as_deref(),
            appdir_resolved: self.appdir_resolved.as_deref(),
            temp_dir: &self.temp_dir,
        }
    }
}

/// `resolve_target` for `env`: with `appdir` as it is, and, when that fails, with `appdir_resolved`. On Linux the path
/// of the AppImage has its symbolic links resolved (when that fails it is kept as it is), so that what is replaced is the
/// file itself and not a link to it.
fn resolve_env_target(env: &Env) -> Result<Target> {
    let first = resolve_target(env.os, env.current_exe, env.appimage, env.appdir);
    let mut target = match (first, env.appdir_resolved) {
        (Err(_), Some(resolved)) => resolve_target(env.os, env.current_exe, env.appimage, Some(resolved.as_os_str()))?,
        (first, _) => first?,
    };
    if env.os == Os::Linux
        && let Ok(real) = fs::canonicalize(&target.path)
    {
        target.path = real;
    }
    Ok(target)
}

/// Removes what the last update left of the old version, when this app can update itself. Anything that goes wrong is
/// ignored: on Windows the old exe can still be running just after an update, and it is removed at the start after.
pub fn remove_previous_backup() {
    let Ok(current) = current_env() else { return };
    if let Ok(target) = resolve_env_target(&current.env()) {
        let _ = remove_backup(&target.path);
    }
}

/// The name of the file in a release that lists the SHA-256 of the others.
const SUMS_NAME: &str = "SHA256SUMS.txt";

/// Downloads the release file for this target and `SHA256SUMS.txt` with `fetch`, checks the file against its SHA-256,
/// takes the app out into a new folder next to it, and swaps it in. Returns what was replaced.
///
/// Fails, changing nothing, and before anything is downloaded, when the app cannot update itself (see `resolve_target`),
/// when on Windows the exe runs from the system's temporary folder (a zip opened without being extracted), when there is
/// no release file for `env.target_triple`, when the release has no download URL for the file or the sums, or when a
/// folder cannot be made next to the app (it cannot be written to).
///
/// Fails, changing nothing, after `SHA256SUMS.txt` is downloaded and before the release file is, when the sums cannot be
/// read as text or have no line for the release file. Fails, changing nothing, when a download fails or the file does not
/// match its SHA-256.
pub fn install_release(release: &crate::update::Release, env: &Env, fetch: impl Fn(&str) -> Result<Vec<u8>>) -> Result<Target> {
    let target = resolve_env_target(env)?;
    // The exe as given is checked too, for when `temp_dir` could not be resolved and is spelled differently from `current_exe`.
    if env.os == Os::Windows && (target.path.starts_with(env.temp_dir) || env.current_exe_unresolved.starts_with(env.temp_dir)) {
        bail!("zip を展開せずに開いたまま起動しているため、更新できません。zip を展開し、展開したフォルダから起動し直してください");
    }
    let asset = crate::update::asset_name(&release.version, env.target_triple)
        .ok_or_else(|| anyhow!("この環境（{}）向けの配布ファイルがありません", env.target_triple))?;
    let kind = archive_kind(&asset).ok_or_else(|| anyhow!("配布ファイルの形式が分かりません: {asset}"))?;
    let asset_url = crate::update::download_url(release, &asset).ok_or_else(|| anyhow!("リリースに {asset} がありません"))?;
    let sums_url = crate::update::download_url(release, SUMS_NAME).ok_or_else(|| anyhow!("リリースに {SUMS_NAME} がありません"))?;

    // Tried before downloading, so that a folder that cannot be written to is found without the download. The folder is
    // removed again at once: the downloads take minutes, and one left in that time stays if the app is closed meanwhile.
    let parent = folder_of(&target.path);
    drop(Staging(create_staging_dir(parent, target.item).map_err(with_write_hint)?));

    let sums = fetch(sums_url).with_context(|| format!("{SUMS_NAME} をダウンロードできません"))?;
    let sums = String::from_utf8(sums).map_err(|_| anyhow!("{SUMS_NAME} を読めません"))?;
    let expected = crate::update::sha256_from_sums(&sums, &asset).ok_or_else(|| anyhow!("{SUMS_NAME} に {asset} のハッシュがありません"))?;
    let data = fetch(asset_url).with_context(|| format!("{asset} をダウンロードできません"))?;
    verify_sha256(&data, &expected)?;

    let work = Staging(create_staging_dir(parent, target.item).map_err(with_write_hint)?);
    let new = extract_item(&data, kind, archive_top(&asset, kind), target.item, target.kind, &work.0)?;
    swap_into_place(&new, &target.path)?;
    Ok(target)
}

/// The name of the folder that holds everything in the release file `name`: the name without its extension.
fn archive_top(name: &str, kind: ArchiveKind) -> &str {
    let extension = match kind {
        ArchiveKind::Zip => ".zip",
        ArchiveKind::TarGz => ".tar.gz",
    };
    name.strip_suffix(extension).unwrap_or(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::fs;
    use std::io::{Cursor, Write};

    #[test]
    fn archive_kind_is_zip_for_a_zip_name() {
        let kind = archive_kind("loudnorm-v0.5.0-x86_64-pc-windows-msvc.zip");

        assert_eq!(kind, Some(ArchiveKind::Zip));
    }

    #[test]
    fn archive_kind_is_tar_gz_for_a_tar_gz_name() {
        let kind = archive_kind("loudnorm-v0.5.0-x86_64-unknown-linux-gnu.tar.gz");

        assert_eq!(kind, Some(ArchiveKind::TarGz));
    }

    #[test]
    fn archive_kind_is_none_for_a_name_that_ends_neither_with_zip_nor_with_tar_gz() {
        for name in [
            "loudnorm-v0.5.0-x86_64-unknown-linux-gnu.tar",
            "loudnorm-v0.5.0-x86_64-unknown-linux-gnu.tgz",
            "loudnorm-v0.5.0-x86_64-unknown-linux-gnu",
        ] {
            let kind = archive_kind(name);

            assert_eq!(kind, None, "{name}");
        }
    }

    /// SHA-256 of no bytes.
    const SHA256_EMPTY: [u8; 32] = [
        0xe3, 0xb0, 0xc4, 0x42, 0x98, 0xfc, 0x1c, 0x14, 0x9a, 0xfb, 0xf4, 0xc8, 0x99, 0x6f, 0xb9, 0x24, //
        0x27, 0xae, 0x41, 0xe4, 0x64, 0x9b, 0x93, 0x4c, 0xa4, 0x95, 0x99, 0x1b, 0x78, 0x52, 0xb8, 0x55,
    ];
    /// SHA-256 of `abc`.
    const SHA256_ABC: [u8; 32] = [
        0xba, 0x78, 0x16, 0xbf, 0x8f, 0x01, 0xcf, 0xea, 0x41, 0x41, 0x40, 0xde, 0x5d, 0xae, 0x22, 0x23, //
        0xb0, 0x03, 0x61, 0xa3, 0x96, 0x17, 0x7a, 0x9c, 0xb4, 0x10, 0xff, 0x61, 0xf2, 0x00, 0x15, 0xad,
    ];

    #[test]
    fn verify_sha256_accepts_data_with_the_expected_hash() {
        for (data, expected) in [(&b""[..], SHA256_EMPTY), (&b"abc"[..], SHA256_ABC)] {
            let result = verify_sha256(data, &expected);

            assert!(result.is_ok(), "{data:?}: {result:?}");
        }
    }

    #[test]
    fn verify_sha256_rejects_data_one_byte_off_the_expected_hash() {
        let mut last_byte_off = SHA256_ABC;
        last_byte_off[31] ^= 1;

        for (data, expected) in [(&b"abd"[..], SHA256_ABC), (&b"abc"[..], last_byte_off)] {
            let result = verify_sha256(data, &expected);

            assert!(result.is_err(), "{data:?} against {expected:02x?}");
        }
    }

    const TOP: &str = "loudnorm-v0.5.0-x";

    /// One item of a test archive. Paths go into the archive exactly as written, unusual ones included.
    enum Entry<'a> {
        /// A regular file with its contents and its Unix mode.
        File(&'a str, &'a [u8], u32),
        Dir(&'a str),
        /// A symbolic link and where it points.
        Symlink(&'a str, &'a str),
        /// A tar hard link and the archive path it links to (zip has none).
        HardLink(&'a str, &'a str),
        /// A zip file made on DOS or Windows: it has no Unix mode, only these DOS attributes (tar has no such entry).
        DosFile(&'a str, &'a [u8], u32),
        /// A tar regular file whose path is not UTF-8 (a zip decodes its names, so it has no such entry).
        NonUtf8File(&'a [u8], &'a [u8]),
    }

    fn archive(kind: ArchiveKind, entries: &[Entry]) -> Vec<u8> {
        match kind {
            ArchiveKind::Zip => zip_archive(entries),
            ArchiveKind::TarGz => tar_gz_archive(entries),
        }
    }

    fn zip_archive(entries: &[Entry]) -> Vec<u8> {
        let mut w = zip::ZipWriter::new(Cursor::new(Vec::new()));
        let options = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
        for entry in entries {
            match *entry {
                Entry::File(path, data, mode) => {
                    w.start_file(path, options.unix_permissions(mode)).unwrap();
                    w.write_all(data).unwrap();
                }
                Entry::Dir(path) => w.add_directory(path, options).unwrap(),
                Entry::Symlink(path, target) => w.add_symlink(path, target, options).unwrap(),
                Entry::HardLink(..) => panic!("a zip has no hard links"),
                Entry::DosFile(path, data, attributes) => {
                    w.start_file(path, options.system(zip::System::Dos).external_attributes(attributes)).unwrap();
                    w.write_all(data).unwrap();
                }
                Entry::NonUtf8File(..) => panic!("a zip name is decoded, never left non-UTF-8"),
            }
        }
        w.finish().unwrap().into_inner()
    }

    fn tar_gz_archive(entries: &[Entry]) -> Vec<u8> {
        let mut b = tar::Builder::new(flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default()));
        for entry in entries {
            let mut h = tar::Header::new_gnu();
            let (path, data): (&[u8], &[u8]) = match *entry {
                Entry::File(path, data, mode) => {
                    h.set_entry_type(tar::EntryType::Regular);
                    h.set_mode(mode);
                    (path.as_bytes(), data)
                }
                Entry::Dir(path) => {
                    h.set_entry_type(tar::EntryType::Directory);
                    h.set_mode(0o755);
                    (path.as_bytes(), b"")
                }
                Entry::Symlink(path, target) => {
                    h.set_entry_type(tar::EntryType::Symlink);
                    h.set_mode(0o777);
                    h.set_link_name(target).unwrap();
                    (path.as_bytes(), b"")
                }
                Entry::HardLink(path, target) => {
                    h.set_entry_type(tar::EntryType::Link);
                    h.set_mode(0o644);
                    h.set_link_name(target).unwrap();
                    (path.as_bytes(), b"")
                }
                Entry::DosFile(..) => panic!("a tar has no DOS attributes"),
                Entry::NonUtf8File(path, data) => {
                    h.set_entry_type(tar::EntryType::Regular);
                    h.set_mode(0o644);
                    (path, data)
                }
            };
            // Header::set_path refuses `..`, so the name is copied in as is.
            h.as_old_mut().name[..path.len()].copy_from_slice(path);
            h.set_size(data.len() as u64);
            h.set_cksum();
            b.append(&h, data).unwrap();
        }
        b.into_inner().unwrap().finish().unwrap()
    }

    /// A temporary folder holding an empty folder `dest`. The temporary folder is returned too, to keep it alive and to
    /// check that nothing is written next to `dest`.
    fn temp_dest() -> (tempfile::TempDir, PathBuf) {
        let tmp = tempfile::tempdir().unwrap();
        let dest = tmp.path().join("dest");
        fs::create_dir(&dest).unwrap();
        (tmp, dest)
    }

    /// Every file, folder and link under `dir`, relative to `dir` with `/` separators, sorted.
    fn paths_under(dir: &Path) -> Vec<String> {
        let mut paths = Vec::new();
        for e in walkdir::WalkDir::new(dir).min_depth(1).sort_by_file_name() {
            let e = e.unwrap();
            let rel = e.path().strip_prefix(dir).unwrap();
            paths.push(rel.components().map(|c| c.as_os_str().to_str().unwrap()).collect::<Vec<_>>().join("/"));
        }
        paths
    }

    /// The message of the error in `result`, with the causes behind it.
    fn error_text<T: std::fmt::Debug>(result: &Result<T>) -> String {
        format!("{:#}", result.as_ref().unwrap_err())
    }

    fn extract_item_writes_the_single_file_and_returns_its_path(kind: ArchiveKind) {
        let data = archive(
            kind,
            &[
                Entry::Dir("loudnorm-v0.5.0-x/"),
                Entry::File("loudnorm-v0.5.0-x/README.md", b"readme", 0o644),
                Entry::File("loudnorm-v0.5.0-x/loudnorm.exe", b"new exe", 0o755),
            ],
        );
        let (_tmp, dest) = temp_dest();

        let path = extract_item(&data, kind, TOP, "loudnorm.exe", ItemKind::File, &dest).unwrap();

        assert_eq!(path, dest.join("loudnorm.exe"));
        assert_eq!(fs::read(&path).unwrap(), b"new exe");
        assert_eq!(paths_under(&dest), ["loudnorm.exe"]);
    }

    /// A `.app` bundle laid out as ditto zips it, next to the README.
    const APP_BUNDLE: &[Entry] = &[
        Entry::Dir("loudnorm-v0.5.0-x/"),
        Entry::File("loudnorm-v0.5.0-x/README.md", b"readme", 0o644),
        Entry::Dir("loudnorm-v0.5.0-x/loudnorm.app/"),
        Entry::Dir("loudnorm-v0.5.0-x/loudnorm.app/Contents/"),
        Entry::File("loudnorm-v0.5.0-x/loudnorm.app/Contents/Info.plist", b"<plist/>", 0o644),
        Entry::Dir("loudnorm-v0.5.0-x/loudnorm.app/Contents/MacOS/"),
        Entry::File("loudnorm-v0.5.0-x/loudnorm.app/Contents/MacOS/loudnorm", b"new binary", 0o755),
    ];

    fn extract_item_writes_the_directory_with_everything_under_it_and_nothing_else(kind: ArchiveKind) {
        let data = archive(kind, APP_BUNDLE);
        let (_tmp, dest) = temp_dest();

        let path = extract_item(&data, kind, TOP, "loudnorm.app", ItemKind::Dir, &dest).unwrap();

        assert_eq!(path, dest.join("loudnorm.app"));
        assert_eq!(fs::read(path.join("Contents/MacOS/loudnorm")).unwrap(), b"new binary");
        assert_eq!(fs::read(path.join("Contents/Info.plist")).unwrap(), b"<plist/>");
        assert_eq!(
            paths_under(&dest),
            [
                "loudnorm.app",
                "loudnorm.app/Contents",
                "loudnorm.app/Contents/Info.plist",
                "loudnorm.app/Contents/MacOS",
                "loudnorm.app/Contents/MacOS/loudnorm",
            ]
        );
    }

    #[cfg(unix)]
    fn extract_item_makes_files_with_an_executable_bit_0o755_and_the_others_0o644(kind: ArchiveKind) {
        use std::os::unix::fs::PermissionsExt;

        let data = archive(
            kind,
            &[
                Entry::File("loudnorm-v0.5.0-x/loudnorm.app/Contents/MacOS/loudnorm", b"new binary", 0o700),
                Entry::File("loudnorm-v0.5.0-x/loudnorm.app/Contents/Info.plist", b"<plist/>", 0o666),
            ],
        );
        let (_tmp, dest) = temp_dest();

        let path = extract_item(&data, kind, TOP, "loudnorm.app", ItemKind::Dir, &dest).unwrap();

        let mode = |p: &str| fs::metadata(path.join(p)).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode("Contents/MacOS/loudnorm"), 0o755);
        assert_eq!(mode("Contents/Info.plist"), 0o644);
    }

    fn extract_item_does_not_take_an_entry_whose_name_only_starts_with_the_item(kind: ArchiveKind) {
        let data = archive(
            kind,
            &[
                Entry::File("loudnorm-v0.5.0-x/loudnorm.exe.bak", b"old exe", 0o755),
                Entry::File("loudnorm-v0.5.0-x/loudnorm.exe", b"new exe", 0o755),
            ],
        );
        let (_tmp, dest) = temp_dest();

        extract_item(&data, kind, TOP, "loudnorm.exe", ItemKind::File, &dest).unwrap();

        assert_eq!(paths_under(&dest), ["loudnorm.exe"]);
        assert_eq!(fs::read(dest.join("loudnorm.exe")).unwrap(), b"new exe");
    }

    fn extract_item_fails_when_the_archive_has_no_item_under_the_top_folder(kind: ArchiveKind) {
        let data = archive(
            kind,
            &[
                Entry::File("loudnorm-v0.4.0-x/loudnorm.exe", b"exe in another folder", 0o755),
                Entry::File("loudnorm-v0.5.0-x/README.md", b"readme", 0o644),
            ],
        );
        let (tmp, dest) = temp_dest();

        let result = extract_item(&data, kind, TOP, "loudnorm.exe", ItemKind::File, &dest);

        assert!(result.is_err(), "{result:?}");
        assert!(error_text(&result).contains("アーカイブに loudnorm-v0.5.0-x/loudnorm.exe がありません"), "{result:?}");
        assert_eq!(paths_under(tmp.path()), ["dest"]);
    }

    fn extract_item_fails_without_overwriting_when_the_item_is_already_in_dest(kind: ArchiveKind) {
        let data = archive(kind, &[Entry::File("loudnorm-v0.5.0-x/loudnorm.exe", b"new exe", 0o755)]);
        let (tmp, dest) = temp_dest();
        fs::write(dest.join("loudnorm.exe"), b"old exe").unwrap();

        let result = extract_item(&data, kind, TOP, "loudnorm.exe", ItemKind::File, &dest);

        assert!(result.is_err(), "{result:?}");
        assert!(error_text(&result).contains(&format!("展開先に既にあります: {}", dest.join("loudnorm.exe").display())), "{result:?}");
        assert_eq!(fs::read(dest.join("loudnorm.exe")).unwrap(), b"old exe");
        assert_eq!(paths_under(tmp.path()), ["dest", "dest/loudnorm.exe"]);
    }

    fn extract_item_fails_and_writes_nothing_when_a_path_under_the_item_has_a_parent_dir_part(kind: ArchiveKind) {
        let data = archive(
            kind,
            &[
                Entry::File("loudnorm-v0.5.0-x/loudnorm.app/Contents/Info.plist", b"<plist/>", 0o644),
                Entry::File("loudnorm-v0.5.0-x/loudnorm.app/../../evil", b"evil", 0o755),
            ],
        );
        let (tmp, dest) = temp_dest();

        let result = extract_item(&data, kind, TOP, "loudnorm.app", ItemKind::Dir, &dest);

        assert!(result.is_err(), "{result:?}");
        assert!(error_text(&result).contains("アーカイブ内のパスが不正です: loudnorm-v0.5.0-x/loudnorm.app/../../evil"), "{result:?}");
        assert_eq!(paths_under(tmp.path()), ["dest"]);
    }

    fn extract_item_fails_and_writes_nothing_when_a_path_under_the_item_has_a_current_dir_part(kind: ArchiveKind) {
        let data = archive(
            kind,
            &[
                Entry::File("loudnorm-v0.5.0-x/loudnorm.app/Contents/Info.plist", b"<plist/>", 0o644),
                Entry::File("loudnorm-v0.5.0-x/loudnorm.app/./Contents/MacOS/loudnorm", b"new binary", 0o755),
            ],
        );
        let (tmp, dest) = temp_dest();

        let result = extract_item(&data, kind, TOP, "loudnorm.app", ItemKind::Dir, &dest);

        assert!(result.is_err(), "{result:?}");
        assert!(error_text(&result).contains("アーカイブ内のパスが不正です: loudnorm-v0.5.0-x/loudnorm.app/./Contents/MacOS/loudnorm"), "{result:?}");
        assert_eq!(paths_under(tmp.path()), ["dest"]);
    }

    fn extract_item_fails_and_writes_nothing_when_a_path_under_the_item_has_a_backslash(kind: ArchiveKind) {
        let data = archive(
            kind,
            &[
                Entry::File("loudnorm-v0.5.0-x/loudnorm.app/Contents/Info.plist", b"<plist/>", 0o644),
                Entry::File("loudnorm-v0.5.0-x/loudnorm.app/..\\..\\evil", b"evil", 0o755),
            ],
        );
        let (tmp, dest) = temp_dest();

        let result = extract_item(&data, kind, TOP, "loudnorm.app", ItemKind::Dir, &dest);

        assert!(result.is_err(), "{result:?}");
        assert!(error_text(&result).contains("アーカイブ内のパスが不正です: loudnorm-v0.5.0-x/loudnorm.app/..\\..\\evil"), "{result:?}");
        assert_eq!(paths_under(tmp.path()), ["dest"]);
    }

    fn extract_item_fails_when_the_item_holds_a_symlink(kind: ArchiveKind) {
        let data = archive(
            kind,
            &[
                Entry::File("loudnorm-v0.5.0-x/loudnorm.app/Contents/Info.plist", b"<plist/>", 0o644),
                Entry::Symlink("loudnorm-v0.5.0-x/loudnorm.app/Contents/link", "Info.plist"),
            ],
        );
        let (tmp, dest) = temp_dest();

        let result = extract_item(&data, kind, TOP, "loudnorm.app", ItemKind::Dir, &dest);

        assert!(result.is_err(), "{result:?}");
        let reason = match kind {
            ArchiveKind::Zip => "シンボリックリンクは展開できません: loudnorm-v0.5.0-x/loudnorm.app/Contents/link",
            ArchiveKind::TarGz => "ファイルでもフォルダでもない項目は展開できません: loudnorm-v0.5.0-x/loudnorm.app/Contents/link",
        };
        assert!(error_text(&result).contains(reason), "{result:?}");
        assert_eq!(paths_under(tmp.path()), ["dest"]);
    }

    fn extract_item_fails_and_writes_nothing_when_a_path_under_the_item_has_an_empty_part(kind: ArchiveKind) {
        let data = archive(
            kind,
            &[
                Entry::File("loudnorm-v0.5.0-x/loudnorm.app/Contents/Info.plist", b"<plist/>", 0o644),
                Entry::File("loudnorm-v0.5.0-x/loudnorm.app/Contents//MacOS/loudnorm", b"new binary", 0o755),
            ],
        );
        let (tmp, dest) = temp_dest();

        let result = extract_item(&data, kind, TOP, "loudnorm.app", ItemKind::Dir, &dest);

        assert!(result.is_err(), "{result:?}");
        assert!(
            error_text(&result).contains("アーカイブ内のパスが不正です: loudnorm-v0.5.0-x/loudnorm.app/Contents//MacOS/loudnorm"),
            "{result:?}"
        );
        assert_eq!(paths_under(tmp.path()), ["dest"]);
    }

    #[cfg(windows)]
    fn extract_item_fails_and_writes_nothing_when_a_path_under_the_item_has_a_drive_prefix(kind: ArchiveKind) {
        let data = archive(
            kind,
            &[
                Entry::File("loudnorm-v0.5.0-x/loudnorm.app/Contents/Info.plist", b"<plist/>", 0o644),
                Entry::File("loudnorm-v0.5.0-x/loudnorm.app/C:evil", b"evil", 0o755),
            ],
        );
        let (tmp, dest) = temp_dest();

        let result = extract_item(&data, kind, TOP, "loudnorm.app", ItemKind::Dir, &dest);

        assert!(result.is_err(), "{result:?}");
        assert!(error_text(&result).contains("アーカイブ内のパスが不正です: loudnorm-v0.5.0-x/loudnorm.app/C:evil"), "{result:?}");
        assert_eq!(paths_under(tmp.path()), ["dest"]);
    }

    fn extract_item_fails_and_writes_nothing_when_a_file_has_an_entry_below_it(kind: ArchiveKind) {
        let data = archive(
            kind,
            &[
                Entry::File("loudnorm-v0.5.0-x/loudnorm.app/Contents/Info.plist", b"<plist/>", 0o644),
                Entry::File("loudnorm-v0.5.0-x/loudnorm.app/Contents/Info.plist/inner", b"inner", 0o644),
            ],
        );
        let (tmp, dest) = temp_dest();

        let result = extract_item(&data, kind, TOP, "loudnorm.app", ItemKind::Dir, &dest);

        assert!(result.is_err(), "{result:?}");
        assert!(
            error_text(&result).contains("アーカイブでファイルとフォルダのパスが重なっています: loudnorm-v0.5.0-x/loudnorm.app/Contents/Info.plist"),
            "{result:?}"
        );
        assert_eq!(paths_under(tmp.path()), ["dest"]);
    }

    fn extract_item_fails_and_writes_nothing_when_a_file_and_a_folder_have_the_same_path(kind: ArchiveKind) {
        let data = archive(
            kind,
            &[
                Entry::Dir("loudnorm-v0.5.0-x/loudnorm.app/Contents/Info.plist/"),
                Entry::File("loudnorm-v0.5.0-x/loudnorm.app/Contents/Info.plist", b"<plist/>", 0o644),
            ],
        );
        let (tmp, dest) = temp_dest();

        let result = extract_item(&data, kind, TOP, "loudnorm.app", ItemKind::Dir, &dest);

        assert!(result.is_err(), "{result:?}");
        assert!(
            error_text(&result).contains("アーカイブでファイルとフォルダのパスが重なっています: loudnorm-v0.5.0-x/loudnorm.app/Contents/Info.plist"),
            "{result:?}"
        );
        assert_eq!(paths_under(tmp.path()), ["dest"]);
    }

    #[cfg(unix)]
    fn extract_item_fails_without_replacing_a_broken_symlink_at_the_item_in_dest(kind: ArchiveKind) {
        let data = archive(kind, &[Entry::File("loudnorm-v0.5.0-x/loudnorm.exe", b"new exe", 0o755)]);
        let (tmp, dest) = temp_dest();
        std::os::unix::fs::symlink("nowhere", dest.join("loudnorm.exe")).unwrap();

        let result = extract_item(&data, kind, TOP, "loudnorm.exe", ItemKind::File, &dest);

        assert!(result.is_err(), "{result:?}");
        assert!(error_text(&result).contains(&format!("展開先に既にあります: {}", dest.join("loudnorm.exe").display())), "{result:?}");
        assert_eq!(fs::read_link(dest.join("loudnorm.exe")).unwrap(), Path::new("nowhere"));
        assert_eq!(paths_under(tmp.path()), ["dest", "dest/loudnorm.exe"]);
    }

    #[cfg(unix)]
    fn extract_item_fails_without_taking_it_as_absent_when_dest_is_not_a_folder(kind: ArchiveKind) {
        let data = archive(kind, &[Entry::File("loudnorm-v0.5.0-x/loudnorm.exe", b"new exe", 0o755)]);
        let tmp = tempfile::tempdir().unwrap();
        let dest = tmp.path().join("dest");
        fs::write(&dest, b"not a folder").unwrap();

        let result = extract_item(&data, kind, TOP, "loudnorm.exe", ItemKind::File, &dest);

        assert!(result.is_err(), "{result:?}");
        assert!(error_text(&result).contains(&format!("展開先を確かめられません: {}", dest.join("loudnorm.exe").display())), "{result:?}");
        assert_eq!(fs::read(&dest).unwrap(), b"not a folder");
        assert_eq!(paths_under(tmp.path()), ["dest"]);
    }

    fn extract_item_fails_and_writes_nothing_when_a_folder_is_wanted_but_the_item_is_a_file(kind: ArchiveKind) {
        let data = archive(kind, &[Entry::File("loudnorm-v0.5.0-x/loudnorm.exe", b"new exe", 0o755)]);
        let (tmp, dest) = temp_dest();

        let result = extract_item(&data, kind, TOP, "loudnorm.exe", ItemKind::Dir, &dest);

        assert!(result.is_err(), "{result:?}");
        assert!(error_text(&result).contains("アーカイブの loudnorm-v0.5.0-x/loudnorm.exe はフォルダではありません"), "{result:?}");
        assert_eq!(paths_under(tmp.path()), ["dest"]);
    }

    fn extract_item_fails_and_writes_nothing_when_a_file_is_wanted_but_the_item_is_a_folder(kind: ArchiveKind) {
        let data = archive(kind, APP_BUNDLE);
        let (tmp, dest) = temp_dest();

        let result = extract_item(&data, kind, TOP, "loudnorm.app", ItemKind::File, &dest);

        assert!(result.is_err(), "{result:?}");
        assert!(error_text(&result).contains("アーカイブの loudnorm-v0.5.0-x/loudnorm.app はファイルではありません"), "{result:?}");
        assert_eq!(paths_under(tmp.path()), ["dest"]);
    }

    /// The name `create_staging_dir` tries as number `n` for `item` in this process.
    fn staging_name_here(item: &str, n: u32) -> String {
        staging_name(item, std::process::id(), n)
    }

    fn extract_item_leaves_a_folder_in_dest_that_has_the_staging_name_alone_and_uses_another_name(kind: ArchiveKind) {
        let data = archive(kind, &[Entry::File("loudnorm-v0.5.0-x/loudnorm.exe", b"new exe", 0o755)]);
        let (_tmp, dest) = temp_dest();
        let taken = dest.join(staging_name_here("loudnorm.exe", 0));
        fs::create_dir(&taken).unwrap();
        fs::write(taken.join("keep.txt"), b"keep").unwrap();

        let path = extract_item(&data, kind, TOP, "loudnorm.exe", ItemKind::File, &dest).unwrap();

        assert_eq!(path, dest.join("loudnorm.exe"));
        assert_eq!(fs::read(&path).unwrap(), b"new exe");
        assert_eq!(fs::read(taken.join("keep.txt")).unwrap(), b"keep");
        assert_eq!(
            paths_under(&dest),
            [staging_name_here("loudnorm.exe", 0), format!("{}/keep.txt", staging_name_here("loudnorm.exe", 0)), "loudnorm.exe".to_owned()]
        );
    }

    fn extract_item_fails_and_leaves_dest_as_it_was_when_every_staging_name_is_taken(kind: ArchiveKind) {
        let data = archive(kind, &[Entry::File("loudnorm-v0.5.0-x/loudnorm.exe", b"new exe", 0o755)]);
        let (_tmp, dest) = temp_dest();
        let mut before = Vec::new();
        for n in 0..100 {
            let taken = dest.join(staging_name_here("loudnorm.exe", n));
            fs::create_dir(&taken).unwrap();
            fs::write(taken.join("keep.txt"), n.to_string()).unwrap();
            before.push(staging_name_here("loudnorm.exe", n));
            before.push(format!("{}/keep.txt", staging_name_here("loudnorm.exe", n)));
        }
        before.sort();

        let result = extract_item(&data, kind, TOP, "loudnorm.exe", ItemKind::File, &dest);

        assert!(result.is_err(), "{result:?}");
        assert!(error_text(&result).contains(&format!("展開用のフォルダを作れません: {}", dest.display())), "{result:?}");
        assert_eq!(paths_under(&dest), before);
        assert_eq!(fs::read(dest.join(staging_name_here("loudnorm.exe", 99)).join("keep.txt")).unwrap(), b"99");
    }

    /// Runs each check above once on a zip and once on a tar.gz, as `on_zip::<check>` and `on_tar_gz::<check>`.
    macro_rules! on_each_archive_kind {
        ($($(#[$attr:meta])* $check:ident),* $(,)?) => {
            mod on_zip {
                $( $(#[$attr])* #[test] fn $check() { super::$check(super::ArchiveKind::Zip) } )*
            }
            mod on_tar_gz {
                $( $(#[$attr])* #[test] fn $check() { super::$check(super::ArchiveKind::TarGz) } )*
            }
        };
    }

    on_each_archive_kind!(
        extract_item_writes_the_single_file_and_returns_its_path,
        extract_item_writes_the_directory_with_everything_under_it_and_nothing_else,
        #[cfg(unix)]
        extract_item_makes_files_with_an_executable_bit_0o755_and_the_others_0o644,
        extract_item_does_not_take_an_entry_whose_name_only_starts_with_the_item,
        extract_item_fails_when_the_archive_has_no_item_under_the_top_folder,
        extract_item_fails_without_overwriting_when_the_item_is_already_in_dest,
        extract_item_fails_and_writes_nothing_when_a_path_under_the_item_has_a_parent_dir_part,
        extract_item_fails_and_writes_nothing_when_a_path_under_the_item_has_a_current_dir_part,
        extract_item_fails_and_writes_nothing_when_a_path_under_the_item_has_a_backslash,
        extract_item_fails_when_the_item_holds_a_symlink,
        extract_item_fails_and_writes_nothing_when_a_path_under_the_item_has_an_empty_part,
        #[cfg(windows)]
        extract_item_fails_and_writes_nothing_when_a_path_under_the_item_has_a_drive_prefix,
        extract_item_fails_and_writes_nothing_when_a_file_has_an_entry_below_it,
        extract_item_fails_and_writes_nothing_when_a_file_and_a_folder_have_the_same_path,
        #[cfg(unix)]
        extract_item_fails_without_replacing_a_broken_symlink_at_the_item_in_dest,
        #[cfg(unix)]
        extract_item_fails_without_taking_it_as_absent_when_dest_is_not_a_folder,
        extract_item_fails_and_writes_nothing_when_a_folder_is_wanted_but_the_item_is_a_file,
        extract_item_fails_and_writes_nothing_when_a_file_is_wanted_but_the_item_is_a_folder,
        extract_item_leaves_a_folder_in_dest_that_has_the_staging_name_alone_and_uses_another_name,
        extract_item_fails_and_leaves_dest_as_it_was_when_every_staging_name_is_taken,
    );

    #[test]
    fn extract_item_fails_when_the_item_holds_a_hard_link_in_a_tar_gz() {
        let data = archive(
            ArchiveKind::TarGz,
            &[
                Entry::File("loudnorm-v0.5.0-x/loudnorm.app/Contents/Info.plist", b"<plist/>", 0o644),
                Entry::HardLink("loudnorm-v0.5.0-x/loudnorm.app/Contents/link", "loudnorm-v0.5.0-x/loudnorm.app/Contents/Info.plist"),
            ],
        );
        let (tmp, dest) = temp_dest();

        let result = extract_item(&data, ArchiveKind::TarGz, TOP, "loudnorm.app", ItemKind::Dir, &dest);

        assert!(result.is_err(), "{result:?}");
        assert!(
            error_text(&result).contains("ファイルでもフォルダでもない項目は展開できません: loudnorm-v0.5.0-x/loudnorm.app/Contents/link"),
            "{result:?}"
        );
        assert_eq!(paths_under(tmp.path()), ["dest"]);
    }

    /// A zip entry name is held as it is, so unlike a tar header's, it can hold a NUL.
    #[test]
    fn extract_item_fails_and_writes_nothing_when_a_zip_path_under_the_item_has_a_nul() {
        let data = archive(
            ArchiveKind::Zip,
            &[
                Entry::File("loudnorm-v0.5.0-x/loudnorm.app/Contents/Info.plist", b"<plist/>", 0o644),
                Entry::File("loudnorm-v0.5.0-x/loudnorm.app/Contents/Info\0plist", b"evil", 0o644),
            ],
        );
        let (tmp, dest) = temp_dest();

        let result = extract_item(&data, ArchiveKind::Zip, TOP, "loudnorm.app", ItemKind::Dir, &dest);

        assert!(result.is_err(), "{result:?}");
        assert!(
            error_text(&result).contains("アーカイブ内のパスが不正です: loudnorm-v0.5.0-x/loudnorm.app/Contents/Info\0plist"),
            "{result:?}"
        );
        assert_eq!(paths_under(tmp.path()), ["dest"]);
    }

    /// A tar header ends the name at a NUL, so only a zip can hold one: see the test above.
    #[test]
    fn extract_item_fails_and_writes_nothing_when_a_tar_gz_path_under_the_item_is_not_utf8() {
        let data = archive(
            ArchiveKind::TarGz,
            &[
                Entry::File("loudnorm-v0.5.0-x/loudnorm.app/Contents/Info.plist", b"<plist/>", 0o644),
                Entry::NonUtf8File(b"loudnorm-v0.5.0-x/loudnorm.app/Contents/\xff", b"evil"),
            ],
        );
        let (tmp, dest) = temp_dest();

        let result = extract_item(&data, ArchiveKind::TarGz, TOP, "loudnorm.app", ItemKind::Dir, &dest);

        assert!(result.is_err(), "{result:?}");
        assert!(
            error_text(&result).contains("アーカイブ内のパスが不正です: loudnorm-v0.5.0-x/loudnorm.app/Contents/\u{fffd}"),
            "{result:?}"
        );
        assert_eq!(paths_under(tmp.path()), ["dest"]);
    }

    /// A zip writer refuses a path twice, so a tar.gz can be built with one directly but a zip only by renaming an entry
    /// afterwards: see `extract_item_fails_and_writes_nothing_when_a_zip_has_the_same_file_path_twice`.
    #[test]
    fn extract_item_fails_and_writes_nothing_when_a_tar_gz_has_the_same_file_path_twice() {
        let data = archive(
            ArchiveKind::TarGz,
            &[
                Entry::File("loudnorm-v0.5.0-x/loudnorm.app/Contents/Info.plist", b"<plist/>", 0o644),
                Entry::File("loudnorm-v0.5.0-x/loudnorm.app/Contents/Info.plist", b"<other/>", 0o644),
            ],
        );
        let (tmp, dest) = temp_dest();

        let result = extract_item(&data, ArchiveKind::TarGz, TOP, "loudnorm.app", ItemKind::Dir, &dest);

        assert!(result.is_err(), "{result:?}");
        assert!(
            error_text(&result).contains("アーカイブに同じパスの項目が複数あります: loudnorm-v0.5.0-x/loudnorm.app/Contents/Info.plist"),
            "{result:?}"
        );
        assert_eq!(paths_under(tmp.path()), ["dest"]);
    }

    /// Writes `to` over every `from` in a zip, in the local and the central headers alike. Both must be the same length.
    fn with_name_replaced(zip: Vec<u8>, from: &[u8], to: &[u8]) -> Vec<u8> {
        assert_eq!(from.len(), to.len());
        let mut zip = zip;
        let mut replaced = 0;
        for i in 0..zip.len().saturating_sub(from.len() - 1) {
            if &zip[i..i + from.len()] == from {
                zip[i..i + from.len()].copy_from_slice(to);
                replaced += 1;
            }
        }
        assert_eq!(replaced, 2, "the name should be in one local and one central header");
        zip
    }

    #[test]
    fn extract_item_fails_and_writes_nothing_when_a_zip_has_the_same_file_path_twice() {
        let data = with_name_replaced(
            archive(
                ArchiveKind::Zip,
                &[
                    Entry::File("loudnorm-v0.5.0-x/loudnorm.app/Contents/Info.plist", b"<plist/>", 0o644),
                    Entry::File("loudnorm-v0.5.0-x/loudnorm.app/Contents/Info.plisx", b"<other/>", 0o644),
                ],
            ),
            b"Contents/Info.plisx",
            b"Contents/Info.plist",
        );
        let (tmp, dest) = temp_dest();

        let result = extract_item(&data, ArchiveKind::Zip, TOP, "loudnorm.app", ItemKind::Dir, &dest);

        assert!(result.is_err(), "{result:?}");
        assert!(error_text(&result).contains("アーカイブに同じパスの項目が複数あります"), "{result:?}");
        assert_eq!(paths_under(tmp.path()), ["dest"]);
    }

    #[test]
    fn extract_item_fails_and_writes_nothing_when_a_zip_has_the_same_path_twice_outside_the_item() {
        let data = with_name_replaced(
            archive(
                ArchiveKind::Zip,
                &[
                    Entry::File("loudnorm-v0.5.0-x/README.md", b"readme", 0o644),
                    Entry::File("loudnorm-v0.5.0-x/README.mx", b"other readme", 0o644),
                    Entry::File("loudnorm-v0.5.0-x/loudnorm.exe", b"new exe", 0o755),
                ],
            ),
            b"x/README.mx",
            b"x/README.md",
        );
        let (tmp, dest) = temp_dest();

        let result = extract_item(&data, ArchiveKind::Zip, TOP, "loudnorm.exe", ItemKind::File, &dest);

        assert!(result.is_err(), "{result:?}");
        assert!(error_text(&result).contains("アーカイブに同じパスの項目が複数あります"), "{result:?}");
        assert_eq!(paths_under(tmp.path()), ["dest"]);
    }

    /// A part of 1000 bytes is over the name limit of every file system, but is an ordinary name to the checks before
    /// writing. (A tar header holds 100 bytes of name, so only a zip can carry one.)
    #[test]
    fn extract_item_removes_what_it_wrote_when_a_write_fails_so_that_it_can_run_again() {
        let too_long = format!("loudnorm-v0.5.0-x/loudnorm.app/Contents/{}", "a".repeat(1000));
        let failing = archive(
            ArchiveKind::Zip,
            &[Entry::File("loudnorm-v0.5.0-x/loudnorm.app/Contents/Info.plist", b"<plist/>", 0o644), Entry::File(&too_long, b"x", 0o644)],
        );
        let good = archive(ArchiveKind::Zip, &[Entry::File("loudnorm-v0.5.0-x/loudnorm.app/Contents/Info.plist", b"<plist/>", 0o644)]);
        let (tmp, dest) = temp_dest();

        let result = extract_item(&failing, ArchiveKind::Zip, TOP, "loudnorm.app", ItemKind::Dir, &dest);

        assert!(result.is_err(), "{result:?}");
        let too_long_file = dest.join(staging_name_here("loudnorm.app", 0)).join("loudnorm.app").join("Contents").join("a".repeat(1000));
        assert!(error_text(&result).contains(&format!("ファイルを書き込めません: {}", too_long_file.display())), "{result:?}");
        assert_eq!(paths_under(tmp.path()), ["dest"]);
        let again = extract_item(&good, ArchiveKind::Zip, TOP, "loudnorm.app", ItemKind::Dir, &dest).unwrap();
        assert_eq!(fs::read(again.join("Contents/Info.plist")).unwrap(), b"<plist/>");
    }

    /// Marks the first entry of a zip as encrypted, in its local and its central header, so that opening it asks for a
    /// password.
    fn with_first_entry_encrypted(mut zip: Vec<u8>) -> Vec<u8> {
        zip[6] |= 1;
        let central = zip.windows(4).position(|w| w == b"PK\x01\x02").unwrap();
        zip[central + 8] |= 1;
        zip
    }

    #[test]
    fn extract_item_ignores_a_zip_entry_outside_the_item_even_when_it_cannot_be_opened() {
        let data = with_first_entry_encrypted(archive(
            ArchiveKind::Zip,
            &[
                Entry::File("loudnorm-v0.5.0-x/README.md", b"readme", 0o644),
                Entry::File("loudnorm-v0.5.0-x/loudnorm.exe", b"new exe", 0o755),
            ],
        ));
        assert!(zip::ZipArchive::new(Cursor::new(&data)).unwrap().by_index(0).is_err(), "the README should not open");
        let (_tmp, dest) = temp_dest();

        let result = extract_item(&data, ArchiveKind::Zip, TOP, "loudnorm.exe", ItemKind::File, &dest);

        assert_eq!(fs::read(result.unwrap()).unwrap(), b"new exe");
    }

    #[cfg(unix)]
    #[test]
    fn extract_item_makes_zip_files_0o644_when_they_have_no_unix_mode() {
        use std::os::unix::fs::PermissionsExt;

        // 0 is no attributes at all; 0x20 is the DOS archive bit, which is what Windows tools set.
        for attributes in [0, 0x20] {
            let data = archive(ArchiveKind::Zip, &[Entry::DosFile("loudnorm-v0.5.0-x/loudnorm.exe", b"new exe", attributes)]);
            let (_tmp, dest) = temp_dest();

            let path = extract_item(&data, ArchiveKind::Zip, TOP, "loudnorm.exe", ItemKind::File, &dest).unwrap();

            let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o644, "DOS attributes {attributes:#x}");
        }
    }

    /// An absolute path written in Unix form; on Windows it gets a drive so that it stays absolute.
    fn abs(unix: &str) -> PathBuf {
        if cfg!(windows) { PathBuf::from(format!("C:{unix}")) } else { PathBuf::from(unix) }
    }

    /// The executable inside a `.app` bundle.
    fn exe_in_bundle(bundle: &Path) -> PathBuf {
        bundle.join("Contents").join("MacOS").join("loudnorm")
    }

    #[test]
    fn resolve_target_on_windows_is_the_running_exe_replaced_by_loudnorm_exe() {
        let exe = abs("/Users/u/apps").join("loudnorm.exe");

        let target = resolve_target(Os::Windows, &exe, None, None).unwrap();

        assert_eq!(target, Target { path: exe, item: "loudnorm.exe", kind: ItemKind::File });
    }

    #[test]
    fn resolve_target_on_windows_keeps_the_name_of_an_exe_not_called_loudnorm_exe() {
        let exe = abs("/Users/u/apps").join("loudnorm-v0.5.0.exe");

        let target = resolve_target(Os::Windows, &exe, None, None).unwrap();

        assert_eq!(target, Target { path: exe, item: "loudnorm.exe", kind: ItemKind::File });
    }

    #[test]
    fn resolve_target_on_linux_is_the_appimage_when_the_exe_runs_inside_appdir() {
        let appimage = abs("/home/u/apps").join("loudnorm.AppImage");
        let appdir = abs("/tmp").join(".mount_abc");
        let exe = appdir.join("usr").join("bin").join("loudnorm");

        let target = resolve_target(Os::Linux, &exe, Some(appimage.as_os_str()), Some(appdir.as_os_str())).unwrap();

        assert_eq!(target, Target { path: appimage, item: "loudnorm.AppImage", kind: ItemKind::File });
    }

    #[test]
    fn resolve_target_on_linux_fails_with_a_message_on_appimage_when_not_run_from_an_appimage() {
        let appimage = abs("/home/u/apps").join("loudnorm.AppImage");
        let appdir = abs("/tmp").join(".mount_abc");
        let exe_in_appdir = appdir.join("usr").join("bin").join("loudnorm");
        let exe_elsewhere = abs("/opt/loudnorm").join("loudnorm");
        let exe_in_sibling = abs("/tmp").join(".mount_abcdef").join("usr").join("bin").join("loudnorm");
        // Relative like the APPDIR it is under, so that only APPDIR being relative tells it apart.
        let exe_in_relative_appdir = Path::new("squashfs-root").join("usr").join("bin").join("loudnorm");
        let cases: [(&str, Option<&OsStr>, Option<&OsStr>, &Path); 8] = [
            ("no APPIMAGE", None, Some(appdir.as_os_str()), &exe_in_appdir),
            ("empty APPIMAGE", Some(OsStr::new("")), Some(appdir.as_os_str()), &exe_in_appdir),
            ("relative APPIMAGE", Some(OsStr::new("loudnorm.AppImage")), Some(appdir.as_os_str()), &exe_in_appdir),
            ("no APPDIR", Some(appimage.as_os_str()), None, &exe_in_appdir),
            ("empty APPDIR", Some(appimage.as_os_str()), Some(OsStr::new("")), &exe_in_appdir),
            ("relative APPDIR", Some(appimage.as_os_str()), Some(OsStr::new("squashfs-root")), &exe_in_relative_appdir),
            ("exe outside APPDIR", Some(appimage.as_os_str()), Some(appdir.as_os_str()), &exe_elsewhere),
            ("exe in a sibling whose name starts with APPDIR", Some(appimage.as_os_str()), Some(appdir.as_os_str()), &exe_in_sibling),
        ];

        for (case, appimage, appdir, exe) in cases {
            let result = resolve_target(Os::Linux, exe, appimage, appdir);

            assert!(result.is_err(), "{case}: {result:?}");
            assert!(error_text(&result).contains("AppImage"), "{case}: {result:?}");
        }
    }

    #[test]
    fn resolve_target_on_macos_is_the_app_bundle_holding_the_exe() {
        let bundle = abs("/Applications").join("loudnorm.app");

        let target = resolve_target(Os::Mac, &exe_in_bundle(&bundle), None, None).unwrap();

        assert_eq!(target, Target { path: bundle, item: "loudnorm.app", kind: ItemKind::Dir });
    }

    #[test]
    fn resolve_target_on_macos_keeps_the_name_of_a_bundle_not_called_loudnorm_app() {
        let bundle = abs("/Users/u/Applications").join("loudnorm 2.app");

        let target = resolve_target(Os::Mac, &exe_in_bundle(&bundle), None, None).unwrap();

        assert_eq!(target, Target { path: bundle, item: "loudnorm.app", kind: ItemKind::Dir });
    }

    #[test]
    fn resolve_target_on_macos_fails_when_the_exe_is_not_in_contents_macos_of_an_app_bundle() {
        let cases = [
            ("outside any bundle", abs("/usr/local/bin").join("loudnorm")),
            ("in Contents/Resources", abs("/Applications/loudnorm.app/Contents/Resources").join("loudnorm")),
            ("directly in the bundle", abs("/Applications/loudnorm.app").join("loudnorm")),
            ("in MacOS without Contents", abs("/Applications/loudnorm.app/MacOS").join("loudnorm")),
            ("in a folder not named .app", exe_in_bundle(&abs("/Applications").join("loudnorm"))),
        ];

        for (case, exe) in cases {
            let result = resolve_target(Os::Mac, &exe, None, None);

            assert!(result.is_err(), "{case}: {result:?}");
            assert!(error_text(&result).contains(".app"), "{case}: {result:?}");
        }
    }

    #[test]
    fn resolve_target_on_macos_fails_with_a_message_on_moving_the_app_when_it_runs_translocated() {
        let bundle = abs("/private/var/folders/ab/xyz/T/AppTranslocation/0123-ABCD/d").join("loudnorm.app");

        let result = resolve_target(Os::Mac, &exe_in_bundle(&bundle), None, None);

        assert!(result.is_err(), "{result:?}");
        assert!(error_text(&result).contains("アプリケーション"), "{result:?}");
    }

    #[test]
    fn launch_path_on_windows_is_the_exe_as_the_app_was_started_not_its_verbatim_form() {
        let unresolved = abs("/Users/u/apps").join("loudnorm.exe");
        let verbatim = PathBuf::from(r"\\?\C:\Users\u\apps\loudnorm.exe");
        let temp = abs("/Users/u/systemp");
        let env = Env { current_exe_unresolved: &unresolved, ..env(Os::Windows, WINDOWS_TRIPLE, &verbatim, &temp) };
        let target = Target { path: verbatim.clone(), item: "loudnorm.exe", kind: ItemKind::File };

        assert_eq!(launch_path(&env, &target), unresolved);
    }

    #[test]
    fn launch_path_on_linux_is_the_replaced_appimage() {
        let path = abs("/home/u/apps").join("loudnorm.AppImage");
        let temp = abs("/tmp");
        // The exe runs from the AppImage's mount, not from the AppImage itself.
        let mounted_exe = temp.join(".mount_loudnoXXXXXX").join("usr").join("bin").join("loudnorm");
        let env = env(Os::Linux, LINUX_TRIPLE, &mounted_exe, &temp);
        let target = Target { path: path.clone(), item: "loudnorm.AppImage", kind: ItemKind::File };

        assert_eq!(launch_path(&env, &target), path);
    }

    #[test]
    fn launch_path_on_macos_is_the_executable_inside_the_app_bundle() {
        let bundle = abs("/Applications").join("loudnorm.app");
        let exe = exe_in_bundle(&bundle);
        let temp = abs("/tmp");
        let env = env(Os::Mac, "aarch64-apple-darwin", &exe, &temp);
        let target = Target { path: bundle.clone(), item: "loudnorm.app", kind: ItemKind::Dir };

        assert_eq!(launch_path(&env, &target), exe);
    }

    #[test]
    fn launch_command_on_linux_runs_the_appimage_extracted_again_when_it_runs_extracted() {
        let path = abs("/home/u/apps").join("loudnorm.AppImage");
        let temp = abs("/tmp");
        let appdir = temp.join("appimage_extracted_0123456789abcdef0123456789abcdef");
        let extracted_exe = appdir.join("usr").join("bin").join("loudnorm");
        let env = Env { appdir: Some(appdir.as_os_str()), ..env(Os::Linux, LINUX_TRIPLE, &extracted_exe, &temp) };
        let target = Target { path: path.clone(), item: "loudnorm.AppImage", kind: ItemKind::File };

        let (program, args) = launch_command(&env, &target);

        assert_eq!(program, path);
        assert_eq!(args, vec![OsString::from("--appimage-extract-and-run")]);
    }

    #[test]
    fn launch_command_on_linux_takes_no_arguments_when_the_appimage_is_mounted() {
        let path = abs("/home/u/apps").join("loudnorm.AppImage");
        let temp = abs("/tmp");
        let appdir = temp.join(".mount_loudnoXXXXXX");
        let mounted_exe = appdir.join("usr").join("bin").join("loudnorm");
        let env = Env { appdir: Some(appdir.as_os_str()), ..env(Os::Linux, LINUX_TRIPLE, &mounted_exe, &temp) };
        let target = Target { path: path.clone(), item: "loudnorm.AppImage", kind: ItemKind::File };

        let (program, args) = launch_command(&env, &target);

        assert_eq!(program, path);
        assert_eq!(args, Vec::<OsString>::new());
    }

    #[test]
    fn launch_command_on_windows_takes_no_arguments() {
        let unresolved = abs("/Users/u/apps").join("loudnorm.exe");
        let verbatim = PathBuf::from(r"\\?\C:\Users\u\apps\loudnorm.exe");
        let temp = abs("/Users/u/systemp");
        let env = Env { current_exe_unresolved: &unresolved, ..env(Os::Windows, WINDOWS_TRIPLE, &verbatim, &temp) };
        let target = Target { path: verbatim.clone(), item: "loudnorm.exe", kind: ItemKind::File };

        let (program, args) = launch_command(&env, &target);

        assert_eq!(program, unresolved);
        assert_eq!(args, Vec::<OsString>::new());
    }

    #[test]
    fn launch_command_on_macos_takes_no_arguments() {
        let bundle = abs("/Applications").join("loudnorm.app");
        let exe = exe_in_bundle(&bundle);
        let temp = abs("/tmp");
        let env = env(Os::Mac, "aarch64-apple-darwin", &exe, &temp);
        let target = Target { path: bundle.clone(), item: "loudnorm.app", kind: ItemKind::Dir };

        let (program, args) = launch_command(&env, &target);

        assert_eq!(program, exe);
        assert_eq!(args, Vec::<OsString>::new());
    }

    #[test]
    fn without_verbatim_prefix_removes_the_prefix_of_a_drive_path() {
        assert_eq!(without_verbatim_prefix(r"\\?\C:\Users\u\apps\loudnorm.exe"), r"C:\Users\u\apps\loudnorm.exe");
    }

    #[test]
    fn without_verbatim_prefix_turns_the_unc_form_into_a_plain_unc_path() {
        assert_eq!(without_verbatim_prefix(r"\\?\UNC\server\share\loudnorm.exe"), r"\\server\share\loudnorm.exe");
    }

    #[test]
    fn without_verbatim_prefix_removes_every_prefix_in_a_message() {
        let text = r"移動できません: \\?\C:\apps\.loudnorm.exe.old → \\?\UNC\server\share\loudnorm.exe: アクセスが拒否されました";

        assert_eq!(
            without_verbatim_prefix(text),
            r"移動できません: C:\apps\.loudnorm.exe.old → \\server\share\loudnorm.exe: アクセスが拒否されました"
        );
    }

    #[test]
    fn without_verbatim_prefix_keeps_text_without_a_prefix() {
        for text in [r"C:\apps\loudnorm.exe", r"\\server\share\loudnorm.exe", "/home/u/loudnorm.AppImage", "更新できません"] {
            assert_eq!(without_verbatim_prefix(text), text);
        }
    }

    #[test]
    fn backup_path_is_the_target_name_between_a_dot_and_old_in_the_same_folder() {
        let dir = abs("/Users/u/apps");
        for (name, backup) in [
            ("loudnorm.exe", ".loudnorm.exe.old"),
            ("loudnorm.AppImage", ".loudnorm.AppImage.old"),
            ("loudnorm.app", ".loudnorm.app.old"),
        ] {
            let path = backup_path(&dir.join(name));

            assert_eq!(path, dir.join(backup), "{name}");
        }
    }

    /// A folder `new` holding a new `loudnorm.exe`, next to an installed `loudnorm.exe`.
    fn installed_exe_and_new_exe(tmp: &Path) -> (PathBuf, PathBuf) {
        let target = tmp.join("loudnorm.exe");
        fs::write(&target, b"old exe").unwrap();
        fs::create_dir(tmp.join("new")).unwrap();
        let new = tmp.join("new").join("loudnorm.exe");
        fs::write(&new, b"new exe").unwrap();
        (target, new)
    }

    #[test]
    fn swap_into_place_puts_the_new_file_at_target_and_the_old_one_at_the_returned_backup() {
        let tmp = tempfile::tempdir().unwrap();
        let (target, new) = installed_exe_and_new_exe(tmp.path());

        let backup = swap_into_place(&new, &target).unwrap();

        assert_eq!(backup, tmp.path().join(".loudnorm.exe.old"));
        assert_eq!(fs::read(&target).unwrap(), b"new exe");
        assert_eq!(fs::read(&backup).unwrap(), b"old exe");
        assert_eq!(paths_under(tmp.path()), [".loudnorm.exe.old", "loudnorm.exe", "new"]);
    }

    #[test]
    fn swap_into_place_puts_the_new_folder_at_target_and_the_old_one_at_the_returned_backup() {
        let tmp = tempfile::tempdir().unwrap();
        let target = tmp.path().join("loudnorm.app");
        fs::create_dir_all(exe_in_bundle(&target).parent().unwrap()).unwrap();
        fs::write(exe_in_bundle(&target), b"old binary").unwrap();
        let new = tmp.path().join("new").join("loudnorm.app");
        fs::create_dir_all(exe_in_bundle(&new).parent().unwrap()).unwrap();
        fs::write(exe_in_bundle(&new), b"new binary").unwrap();

        let backup = swap_into_place(&new, &target).unwrap();

        assert_eq!(backup, tmp.path().join(".loudnorm.app.old"));
        assert_eq!(fs::read(exe_in_bundle(&target)).unwrap(), b"new binary");
        assert_eq!(fs::read(exe_in_bundle(&backup)).unwrap(), b"old binary");
        assert_eq!(paths_under(&tmp.path().join("new")), Vec::<String>::new());
    }

    #[test]
    fn swap_into_place_replaces_a_backup_folder_left_by_an_earlier_update() {
        let tmp = tempfile::tempdir().unwrap();
        let target = tmp.path().join("loudnorm.app");
        fs::create_dir_all(exe_in_bundle(&target).parent().unwrap()).unwrap();
        fs::write(exe_in_bundle(&target), b"old binary").unwrap();
        let earlier = tmp.path().join(".loudnorm.app.old");
        fs::create_dir_all(exe_in_bundle(&earlier).parent().unwrap()).unwrap();
        fs::write(exe_in_bundle(&earlier), b"older binary").unwrap();
        fs::write(earlier.join("stale.txt"), b"stale").unwrap();
        let new = tmp.path().join("new").join("loudnorm.app");
        fs::create_dir_all(exe_in_bundle(&new).parent().unwrap()).unwrap();
        fs::write(exe_in_bundle(&new), b"new binary").unwrap();

        let backup = swap_into_place(&new, &target).unwrap();

        assert_eq!(backup, earlier);
        assert_eq!(fs::read(exe_in_bundle(&target)).unwrap(), b"new binary");
        assert_eq!(
            paths_under(&backup),
            ["Contents", "Contents/MacOS", "Contents/MacOS/loudnorm"],
            "the earlier backup should be gone, stale.txt included"
        );
        assert_eq!(fs::read(exe_in_bundle(&backup)).unwrap(), b"old binary");
    }

    #[test]
    fn swap_into_place_fails_and_leaves_target_as_it_was_when_new_is_missing() {
        let tmp = tempfile::tempdir().unwrap();
        let target = tmp.path().join("loudnorm.exe");
        fs::write(&target, b"old exe").unwrap();
        let new = tmp.path().join("missing").join("loudnorm.exe");

        let result = swap_into_place(&new, &target);

        assert!(result.is_err(), "{result:?}");
        assert_eq!(fs::read(&target).unwrap(), b"old exe");
        assert_eq!(paths_under(tmp.path()), ["loudnorm.exe"]);
    }

    #[cfg(unix)]
    #[test]
    fn swap_into_place_keeps_the_executable_mode_of_the_new_file() {
        use std::os::unix::fs::PermissionsExt;

        let tmp = tempfile::tempdir().unwrap();
        let target = tmp.path().join("loudnorm.AppImage");
        fs::write(&target, b"old image").unwrap();
        fs::create_dir(tmp.path().join("new")).unwrap();
        let new = tmp.path().join("new").join("loudnorm.AppImage");
        fs::write(&new, b"new image").unwrap();
        fs::set_permissions(&new, fs::Permissions::from_mode(0o755)).unwrap();

        swap_into_place(&new, &target).unwrap();

        assert_eq!(fs::metadata(&target).unwrap().permissions().mode() & 0o777, 0o755);
    }

    #[test]
    fn remove_backup_removes_a_backup_file_and_leaves_target() {
        let tmp = tempfile::tempdir().unwrap();
        let target = tmp.path().join("loudnorm.exe");
        fs::write(&target, b"new exe").unwrap();
        fs::write(tmp.path().join(".loudnorm.exe.old"), b"old exe").unwrap();

        remove_backup(&target).unwrap();

        assert_eq!(paths_under(tmp.path()), ["loudnorm.exe"]);
    }

    #[test]
    fn remove_backup_removes_a_backup_folder_with_everything_in_it_and_leaves_target() {
        let tmp = tempfile::tempdir().unwrap();
        let target = tmp.path().join("loudnorm.app");
        fs::create_dir(&target).unwrap();
        let backup = tmp.path().join(".loudnorm.app.old");
        fs::create_dir_all(exe_in_bundle(&backup).parent().unwrap()).unwrap();
        fs::write(exe_in_bundle(&backup), b"old binary").unwrap();

        remove_backup(&target).unwrap();

        assert_eq!(paths_under(tmp.path()), ["loudnorm.app"]);
    }

    #[test]
    fn remove_backup_succeeds_and_changes_nothing_when_there_is_no_backup() {
        let tmp = tempfile::tempdir().unwrap();
        let target = tmp.path().join("loudnorm.exe");
        fs::write(&target, b"new exe").unwrap();

        let result = remove_backup(&target);

        assert!(result.is_ok(), "{result:?}");
        assert_eq!(paths_under(tmp.path()), ["loudnorm.exe"]);
    }

    #[test]
    fn remove_backup_succeeds_and_changes_nothing_when_the_folder_of_target_does_not_exist() {
        let tmp = tempfile::tempdir().unwrap();
        let target = tmp.path().join("missing").join("loudnorm.exe");

        let result = remove_backup(&target);

        assert!(result.is_ok(), "{result:?}");
    }

    #[test]
    fn remove_backup_also_removes_backups_under_other_names_and_leaves_names_that_only_look_alike() {
        let tmp = tempfile::tempdir().unwrap();
        let target = tmp.path().join("loudnorm.exe");
        fs::write(&target, b"new exe").unwrap();
        fs::write(tmp.path().join(".loudnorm.exe.old"), b"old exe").unwrap();
        fs::write(tmp.path().join(".loudnorm.exe.old-123-0"), b"older exe").unwrap();
        fs::create_dir(tmp.path().join(".loudnorm.exe.old-123-1")).unwrap();
        fs::write(tmp.path().join(".loudnorm.exe.old-123-1").join("inner"), b"inner").unwrap();
        fs::write(tmp.path().join(".loudnorm.exe.older"), b"not a backup").unwrap();
        fs::write(tmp.path().join(".loudnorm.exe.old-notes"), b"not a backup either").unwrap();
        fs::write(tmp.path().join(".loudnorm.exe.old-123"), b"not a backup, no second number").unwrap();
        fs::write(tmp.path().join(".loudnorm.exe.old-12-ab"), b"not a backup, second part not a number").unwrap();
        fs::write(tmp.path().join(".other.exe.old"), b"another app's backup").unwrap();

        remove_backup(&target).unwrap();

        assert_eq!(
            paths_under(tmp.path()),
            [".loudnorm.exe.old-12-ab", ".loudnorm.exe.old-123", ".loudnorm.exe.old-notes", ".loudnorm.exe.older", ".other.exe.old", "loudnorm.exe"]
        );
    }

    /// A remove that fails for `stuck`, as it does on Windows for the exe of a process still running, and works as usual for
    /// any other path.
    fn failing_to_remove(stuck: PathBuf) -> impl Fn(&Path) -> std::io::Result<()> {
        move |path| if path == stuck { Err(std::io::Error::new(ErrorKind::PermissionDenied, "in use")) } else { remove_path(path) }
    }

    #[test]
    fn remove_backup_removes_the_others_and_then_fails_when_one_cannot_be_removed() {
        let tmp = tempfile::tempdir().unwrap();
        let target = tmp.path().join("loudnorm.exe");
        fs::write(&target, b"new exe").unwrap();
        let stuck = tmp.path().join(".loudnorm.exe.old");
        fs::write(&stuck, b"old exe").unwrap();
        fs::write(tmp.path().join(".loudnorm.exe.old-123-0"), b"older exe").unwrap();

        let result = remove_backup_with(&target, failing_to_remove(stuck.clone()));

        assert!(result.is_err(), "{result:?}");
        assert!(error_text(&result).contains(&format!("前の版の退避先を消せません: {}", stuck.display())), "{result:?}");
        assert_eq!(paths_under(tmp.path()), [".loudnorm.exe.old", "loudnorm.exe"]);
    }

    #[cfg(unix)]
    #[test]
    fn remove_backup_removes_only_the_link_when_the_backup_is_a_link_to_a_folder() {
        let tmp = tempfile::tempdir().unwrap();
        let target = tmp.path().join("loudnorm.exe");
        fs::write(&target, b"new exe").unwrap();
        let outside = tmp.path().join("outside");
        fs::create_dir(&outside).unwrap();
        fs::write(outside.join("keep.txt"), b"keep").unwrap();
        std::os::unix::fs::symlink(&outside, tmp.path().join(".loudnorm.exe.old")).unwrap();

        remove_backup(&target).unwrap();

        assert_eq!(paths_under(tmp.path()), ["loudnorm.exe", "outside", "outside/keep.txt"]);
        assert_eq!(fs::read(outside.join("keep.txt")).unwrap(), b"keep");
    }

    #[test]
    fn swap_into_place_fails_and_leaves_new_as_it_was_when_target_is_missing() {
        let tmp = tempfile::tempdir().unwrap();
        fs::create_dir(tmp.path().join("new")).unwrap();
        let new = tmp.path().join("new").join("loudnorm.exe");
        fs::write(&new, b"new exe").unwrap();
        let target = tmp.path().join("loudnorm.exe");

        let result = swap_into_place(&new, &target);

        assert!(result.is_err(), "{result:?}");
        assert!(error_text(&result).contains(&format!("今の版を退避できません: {}", target.display())), "{result:?}");
        assert_eq!(fs::read(&new).unwrap(), b"new exe");
        assert_eq!(paths_under(tmp.path()), ["new", "new/loudnorm.exe"]);
    }

    #[test]
    fn swap_into_place_works_when_a_backup_under_another_name_is_left() {
        let tmp = tempfile::tempdir().unwrap();
        let (target, new) = installed_exe_and_new_exe(tmp.path());
        fs::write(tmp.path().join(".loudnorm.exe.old-123-0"), b"older exe").unwrap();

        let backup = swap_into_place(&new, &target).unwrap();

        assert_eq!(backup, tmp.path().join(".loudnorm.exe.old"));
        assert_eq!(fs::read(&target).unwrap(), b"new exe");
        assert_eq!(fs::read(&backup).unwrap(), b"old exe");
    }

    #[test]
    fn swap_into_place_moves_an_earlier_backup_it_cannot_remove_to_another_name_and_goes_on() {
        let tmp = tempfile::tempdir().unwrap();
        let (target, new) = installed_exe_and_new_exe(tmp.path());
        let earlier = tmp.path().join(".loudnorm.exe.old");
        fs::write(&earlier, b"earlier exe").unwrap();

        let backup = swap_into_place_with(&new, &target, failing_to_remove(earlier.clone()), rename_with_retry).unwrap();

        let moved_to = format!(".loudnorm.exe.old-{}-0", std::process::id());
        assert_eq!(backup, earlier);
        assert_eq!(fs::read(&target).unwrap(), b"new exe");
        assert_eq!(fs::read(&backup).unwrap(), b"old exe");
        assert_eq!(fs::read(tmp.path().join(&moved_to)).unwrap(), b"earlier exe");
        assert_eq!(paths_under(tmp.path()), [".loudnorm.exe.old".to_owned(), moved_to, "loudnorm.exe".to_owned(), "new".to_owned()]);
    }

    #[test]
    fn swap_into_place_moves_an_earlier_backup_it_cannot_remove_to_a_name_not_taken() {
        let tmp = tempfile::tempdir().unwrap();
        let (target, new) = installed_exe_and_new_exe(tmp.path());
        let earlier = tmp.path().join(".loudnorm.exe.old");
        fs::write(&earlier, b"earlier exe").unwrap();
        let taken = tmp.path().join(format!(".loudnorm.exe.old-{}-0", std::process::id()));
        fs::write(&taken, b"taken").unwrap();

        swap_into_place_with(&new, &target, failing_to_remove(earlier.clone()), rename_with_retry).unwrap();

        assert_eq!(fs::read(&taken).unwrap(), b"taken");
        let moved_to = tmp.path().join(format!(".loudnorm.exe.old-{}-1", std::process::id()));
        assert_eq!(fs::read(&moved_to).unwrap(), b"earlier exe");
    }

    #[test]
    fn swap_into_place_fails_and_leaves_target_as_it_was_when_an_earlier_backup_cannot_be_removed_or_moved() {
        let tmp = tempfile::tempdir().unwrap();
        let (target, new) = installed_exe_and_new_exe(tmp.path());
        let earlier = tmp.path().join(".loudnorm.exe.old");
        fs::write(&earlier, b"earlier exe").unwrap();
        for n in 0..BACKUP_ALIAS_TRIES {
            fs::write(tmp.path().join(format!(".loudnorm.exe.old-{}-{n}", std::process::id())), b"taken").unwrap();
        }

        let result = swap_into_place_with(&new, &target, failing_to_remove(earlier.clone()), rename_with_retry);

        assert!(result.is_err(), "{result:?}");
        assert!(error_text(&result).contains(&format!("前の版の退避先を消せず、別の名前にも移せません: {}", earlier.display())), "{result:?}");
        assert!(error_text(&result).contains("in use"), "the reason the earlier backup could not be removed is missing: {result:?}");
        assert_eq!(fs::read(&target).unwrap(), b"old exe");
        assert_eq!(fs::read(&earlier).unwrap(), b"earlier exe");
        assert_eq!(fs::read(&new).unwrap(), b"new exe");
    }

    /// A rename that fails for each path in `stuck` as the path to move from, and works as usual for any other.
    fn failing_to_rename(stuck: Vec<PathBuf>) -> impl Fn(&Path, &Path) -> std::io::Result<()> {
        move |from, to| {
            if stuck.iter().any(|path| path == from) { Err(std::io::Error::new(ErrorKind::PermissionDenied, "cannot be moved")) } else { fs::rename(from, to) }
        }
    }

    #[test]
    fn swap_into_place_reports_why_an_earlier_backup_could_not_be_removed_when_it_cannot_be_moved_either() {
        let tmp = tempfile::tempdir().unwrap();
        let (target, new) = installed_exe_and_new_exe(tmp.path());
        let earlier = tmp.path().join(".loudnorm.exe.old");
        fs::write(&earlier, b"earlier exe").unwrap();

        let result = swap_into_place_with(&new, &target, failing_to_remove(earlier.clone()), failing_to_rename(vec![earlier.clone()]));

        assert!(result.is_err(), "{result:?}");
        let text = error_text(&result);
        assert!(text.contains(&format!("前の版の退避先を消せず、別の名前にも移せません: {}", earlier.display())), "{result:?}");
        assert!(text.contains("in use"), "the reason the earlier backup could not be removed is missing: {result:?}");
        assert!(text.contains("cannot be moved"), "the reason the earlier backup could not be moved is missing: {result:?}");
        assert_eq!(fs::read(&target).unwrap(), b"old exe");
        assert_eq!(fs::read(&earlier).unwrap(), b"earlier exe");
    }

    #[test]
    fn swap_into_place_tells_to_move_the_app_to_a_writable_place_when_the_old_version_cannot_be_moved_aside_for_lack_of_permission() {
        let tmp = tempfile::tempdir().unwrap();
        let (target, new) = installed_exe_and_new_exe(tmp.path());

        let result = swap_into_place_with(&new, &target, remove_path, failing_to_rename(vec![target.clone()]));

        assert!(result.is_err(), "{result:?}");
        let text = error_text(&result);
        assert!(text.contains("書き込める場所に置いてから更新してください"), "{result:?}");
        assert!(text.contains(&format!("今の版を退避できません: {}", target.display())), "{result:?}");
        assert_eq!(fs::read(&target).unwrap(), b"old exe");
    }

    #[test]
    fn swap_into_place_does_not_tell_to_move_the_app_when_the_old_version_cannot_be_moved_aside_for_another_reason() {
        let tmp = tempfile::tempdir().unwrap();
        let (target, new) = installed_exe_and_new_exe(tmp.path());
        let rename_that_is_refused = |_: &Path, _: &Path| Err(std::io::Error::other("cannot be moved"));

        let result = swap_into_place_with(&new, &target, remove_path, rename_that_is_refused);

        assert!(result.is_err(), "{result:?}");
        assert!(error_text(&result).contains(&format!("今の版を退避できません: {}", target.display())), "{result:?}");
        assert!(!error_text(&result).contains("書き込める場所に置いてから更新してください"), "{result:?}");
    }

    #[test]
    fn swap_into_place_goes_on_when_an_earlier_backup_is_gone_by_the_time_it_is_removed() {
        let tmp = tempfile::tempdir().unwrap();
        let (target, new) = installed_exe_and_new_exe(tmp.path());
        fs::write(tmp.path().join(".loudnorm.exe.old"), b"earlier exe").unwrap();
        let removed_by_someone_else = |path: &Path| {
            remove_path(path)?;
            Err(std::io::Error::from(ErrorKind::NotFound))
        };

        let result = swap_into_place_with(&new, &target, removed_by_someone_else, rename_with_retry);

        assert_eq!(result.as_ref().ok(), Some(&tmp.path().join(".loudnorm.exe.old")), "{result:?}");
        assert_eq!(fs::read(&target).unwrap(), b"new exe");
        assert_eq!(fs::read(tmp.path().join(".loudnorm.exe.old")).unwrap(), b"old exe");
        assert_eq!(paths_under(tmp.path()), [".loudnorm.exe.old", "loudnorm.exe", "new"]);
    }

    #[test]
    fn swap_into_place_names_where_the_old_version_is_when_it_can_neither_put_the_new_one_in_place_nor_move_the_old_one_back() {
        let tmp = tempfile::tempdir().unwrap();
        let (target, new) = installed_exe_and_new_exe(tmp.path());
        let backup = backup_path(&target);

        let result = swap_into_place_with(&new, &target, remove_path, failing_to_rename(vec![new.clone(), backup.clone()]));

        assert!(result.is_err(), "{result:?}");
        assert!(error_text(&result).contains(&format!("新しい版を置けません: {}", target.display())), "{result:?}");
        assert!(error_text(&result).contains(&backup.display().to_string()), "the old version's place is missing: {result:?}");
        assert_eq!(fs::read(&backup).unwrap(), b"old exe");
        assert_eq!(fs::read(&new).unwrap(), b"new exe");
        assert_eq!(paths_under(tmp.path()), [".loudnorm.exe.old", "new", "new/loudnorm.exe"]);
    }

    #[test]
    fn swap_into_place_fails_and_puts_the_old_version_back_when_the_new_one_cannot_be_put_in_place() {
        let tmp = tempfile::tempdir().unwrap();
        let (target, new) = installed_exe_and_new_exe(tmp.path());

        let result = swap_into_place_with(&new, &target, remove_path, failing_to_rename(vec![new.clone()]));

        assert!(result.is_err(), "{result:?}");
        assert!(error_text(&result).contains(&format!("新しい版を置けません: {}", target.display())), "{result:?}");
        assert_eq!(fs::read(&target).unwrap(), b"old exe");
        assert_eq!(fs::read(&new).unwrap(), b"new exe");
        assert_eq!(paths_under(tmp.path()), ["loudnorm.exe", "new", "new/loudnorm.exe"]);
    }

    /// Runs `retry_rename` with a rename that fails with `error(n)` on try number `n` for `failures` tries and works after
    /// that. Returns what it returned, how many times it renamed, and the waits it made.
    fn retry_after_failures(failures: u32, error: impl Fn(u32) -> std::io::Error) -> (std::io::Result<()>, u32, Vec<std::time::Duration>) {
        let tries = std::cell::Cell::new(0);
        let waits = std::cell::RefCell::new(Vec::new());
        let rename = |_: &Path, _: &Path| {
            tries.set(tries.get() + 1);
            if tries.get() <= failures { Err(error(tries.get())) } else { Ok(()) }
        };

        let result = retry_rename(Path::new("from"), Path::new("to"), rename, |wait| waits.borrow_mut().push(wait));

        (result, tries.get(), waits.into_inner())
    }

    fn permission_denied(n: u32) -> std::io::Error {
        std::io::Error::new(ErrorKind::PermissionDenied, format!("try {n}"))
    }

    #[test]
    fn retry_rename_succeeds_after_permission_denied_fewer_than_five_times_waiting_250ms_between_tries() {
        for failures in 0..=4 {
            let (result, tries, waits) = retry_after_failures(failures, permission_denied);

            assert!(result.is_ok(), "{failures} failures: {result:?}");
            assert_eq!(tries, failures + 1, "{failures} failures");
            assert_eq!(waits, vec![std::time::Duration::from_millis(250); failures as usize], "{failures} failures");
        }
    }

    #[test]
    fn retry_rename_tries_again_after_a_sharing_violation() {
        let sharing_violation = |_| std::io::Error::from_raw_os_error(32);

        let (result, tries, waits) = retry_after_failures(2, sharing_violation);

        assert!(result.is_ok(), "{result:?}");
        assert_eq!(tries, 3);
        assert_eq!(waits, vec![std::time::Duration::from_millis(250); 2]);
    }

    #[test]
    fn retry_rename_gives_up_with_the_last_error_after_five_tries() {
        let (result, tries, waits) = retry_after_failures(5, permission_denied);

        assert_eq!(result.unwrap_err().to_string(), "try 5");
        assert_eq!(tries, 5);
        assert_eq!(waits, vec![std::time::Duration::from_millis(250); 4]);
    }

    #[test]
    fn retry_rename_fails_at_once_when_the_error_is_not_one_that_goes_away() {
        let not_found = |_| std::io::Error::from(ErrorKind::NotFound);

        let (result, tries, waits) = retry_after_failures(1, not_found);

        assert_eq!(result.unwrap_err().kind(), ErrorKind::NotFound);
        assert_eq!(tries, 1);
        assert_eq!(waits, Vec::<std::time::Duration>::new());
    }

    /// Where the files of the release v0.5.0 of this repository are downloaded from.
    const DOWNLOADS_V0_5_0: &str = "https://github.com/htsign/loudnorm/releases/download/v0.5.0/";

    const WINDOWS_TRIPLE: &str = "x86_64-pc-windows-msvc";
    const WINDOWS_ASSET: &str = "loudnorm-v0.5.0-x86_64-pc-windows-msvc.zip";
    const WINDOWS_TOP: &str = "loudnorm-v0.5.0-x86_64-pc-windows-msvc";

    /// The release v0.5.0 with `assets` as its `(name, url)` files.
    fn release_v0_5_0(assets: &[(&str, &str)]) -> crate::update::Release {
        crate::update::Release {
            version: crate::update::Version::parse("0.5.0").unwrap(),
            url: "https://github.com/htsign/loudnorm/releases/tag/v0.5.0".to_owned(),
            assets: assets.iter().map(|&(name, url)| crate::update::Asset { name: name.to_owned(), url: url.to_owned() }).collect(),
        }
    }

    /// The release v0.5.0 with each of `names` at its own download URL.
    fn release_with(names: &[&str]) -> crate::update::Release {
        let urls: Vec<String> = names.iter().map(|name| format!("{DOWNLOADS_V0_5_0}{name}")).collect();
        let assets: Vec<(&str, &str)> = names.iter().copied().zip(urls.iter().map(String::as_str)).collect();
        release_v0_5_0(&assets)
    }

    /// A `SHA256SUMS.txt` line for `data` named `name`, as `sha256sum` writes it.
    fn sums_line(name: &str, data: &[u8]) -> String {
        let hex: String = Sha256::digest(data).iter().map(|b| format!("{b:02x}")).collect();
        format!("{hex}  {name}\n")
    }

    /// A stand-in for downloading: it answers the download URL of v0.5.0 of each file it holds with the file, fails on
    /// any other URL, and records every URL it is asked for.
    struct Downloads {
        files: Vec<(String, Vec<u8>)>,
        asked: std::cell::RefCell<Vec<String>>,
    }

    impl Downloads {
        fn new(files: &[(&str, &[u8])]) -> Downloads {
            let files = files.iter().map(|&(name, data)| (format!("{DOWNLOADS_V0_5_0}{name}"), data.to_vec())).collect();
            Downloads { files, asked: std::cell::RefCell::new(Vec::new()) }
        }

        /// The release file `asset` holding `data`, and a `SHA256SUMS.txt` listing it correctly.
        fn release_file(asset: &str, data: &[u8]) -> Downloads {
            Downloads::new(&[(asset, data), ("SHA256SUMS.txt", sums_line(asset, data).as_bytes())])
        }

        fn fetch(&self, url: &str) -> Result<Vec<u8>> {
            self.asked.borrow_mut().push(url.to_owned());
            match self.files.iter().find(|(u, _)| u == url) {
                Some((_, data)) => Ok(data.clone()),
                None => bail!("no such download: {url}"),
            }
        }

        fn asked(&self) -> Vec<String> {
            self.asked.borrow().clone()
        }
    }

    /// An `Env` for `os` and `target_triple` with no AppImage variables.
    fn env<'a>(os: Os, target_triple: &'a str, current_exe: &'a Path, temp_dir: &'a Path) -> Env<'a> {
        Env { os, target_triple, current_exe, current_exe_unresolved: current_exe, appimage: None, appdir: None, appdir_resolved: None, temp_dir }
    }

    /// `<tmp>/app/loudnorm.exe` holding `old exe`, and an empty `<tmp>/systemp` for the system's temporary folder. Returns
    /// the app's folder, the exe and the temporary folder.
    fn installed_windows_exe(tmp: &Path) -> (PathBuf, PathBuf, PathBuf) {
        let app = tmp.join("app");
        fs::create_dir(&app).unwrap();
        let exe = app.join("loudnorm.exe");
        fs::write(&exe, b"old exe").unwrap();
        let systemp = tmp.join("systemp");
        fs::create_dir(&systemp).unwrap();
        (app, exe, systemp)
    }

    /// The Windows release zip, holding `new exe` as the exe next to the README.
    fn windows_zip() -> Vec<u8> {
        archive(
            ArchiveKind::Zip,
            &[
                Entry::Dir(&format!("{WINDOWS_TOP}/")),
                Entry::File(&format!("{WINDOWS_TOP}/README.md"), b"readme", 0o644),
                Entry::File(&format!("{WINDOWS_TOP}/loudnorm.exe"), b"new exe", 0o755),
            ],
        )
    }

    #[test]
    fn install_release_on_windows_puts_the_new_exe_in_place_keeps_the_old_one_as_the_backup_and_leaves_no_work_folder() {
        let tmp = tempfile::tempdir().unwrap();
        let (app, exe, systemp) = installed_windows_exe(tmp.path());
        let downloads = Downloads::release_file(WINDOWS_ASSET, &windows_zip());

        let result = install_release(&release_with(&[WINDOWS_ASSET, "SHA256SUMS.txt"]), &env(Os::Windows, WINDOWS_TRIPLE, &exe, &systemp), |url| {
            downloads.fetch(url)
        });

        assert_eq!(result.unwrap(), Target { path: exe.clone(), item: "loudnorm.exe", kind: ItemKind::File });
        assert_eq!(fs::read(&exe).unwrap(), b"new exe");
        assert_eq!(fs::read(app.join(".loudnorm.exe.old")).unwrap(), b"old exe");
        assert_eq!(paths_under(&app), [".loudnorm.exe.old", "loudnorm.exe"]);
    }

    const LINUX_TRIPLE: &str = "x86_64-unknown-linux-gnu";
    const LINUX_ASSET: &str = "loudnorm-v0.5.0-x86_64-unknown-linux-gnu.tar.gz";
    const LINUX_TOP: &str = "loudnorm-v0.5.0-x86_64-unknown-linux-gnu";

    /// `<tmp>/app/loudnorm.AppImage` holding `old image`, and an empty `<tmp>/systemp`. Returns the app's folder, the
    /// AppImage and the temporary folder.
    fn installed_appimage(tmp: &Path) -> (PathBuf, PathBuf, PathBuf) {
        let app = tmp.join("app");
        fs::create_dir(&app).unwrap();
        let appimage = app.join("loudnorm.AppImage");
        fs::write(&appimage, b"old image").unwrap();
        let systemp = tmp.join("systemp");
        fs::create_dir(&systemp).unwrap();
        (app, appimage, systemp)
    }

    /// The Linux release tar.gz, holding `new image` as the AppImage next to the README.
    fn linux_tar_gz() -> Vec<u8> {
        archive(
            ArchiveKind::TarGz,
            &[
                Entry::Dir(&format!("{LINUX_TOP}/")),
                Entry::File(&format!("{LINUX_TOP}/README.md"), b"readme", 0o644),
                Entry::File(&format!("{LINUX_TOP}/loudnorm.AppImage"), b"new image", 0o755),
            ],
        )
    }

    /// The root of `tmp` with its links resolved. Used for the Linux tests that compare the replaced path: `install_release`
    /// resolves it on Linux, and the temporary folder is spelled through links on some systems (macOS `/var`, Windows 8.3 names).
    fn resolved_root(tmp: &tempfile::TempDir) -> PathBuf {
        fs::canonicalize(tmp.path()).unwrap()
    }

    #[test]
    fn install_release_on_linux_replaces_the_appimage_the_exe_runs_from() {
        let tmp = tempfile::tempdir().unwrap();
        let root = resolved_root(&tmp);
        let (app, appimage, systemp) = installed_appimage(&root);
        let appdir = root.join("mnt");
        let exe = appdir.join("usr").join("bin").join("loudnorm");
        let downloads = Downloads::release_file(LINUX_ASSET, &linux_tar_gz());
        let env = Env { appimage: Some(appimage.as_os_str()), appdir: Some(appdir.as_os_str()), ..env(Os::Linux, LINUX_TRIPLE, &exe, &systemp) };

        let result = install_release(&release_with(&[LINUX_ASSET, "SHA256SUMS.txt"]), &env, |url| downloads.fetch(url));

        assert_eq!(result.unwrap(), Target { path: appimage.clone(), item: "loudnorm.AppImage", kind: ItemKind::File });
        assert_eq!(fs::read(&appimage).unwrap(), b"new image");
        assert_eq!(fs::read(app.join(".loudnorm.AppImage.old")).unwrap(), b"old image");
        assert_eq!(paths_under(&app), [".loudnorm.AppImage.old", "loudnorm.AppImage"]);
    }

    #[test]
    fn install_release_on_linux_replaces_the_appimage_when_only_the_resolved_appdir_holds_the_exe() {
        let tmp = tempfile::tempdir().unwrap();
        let root = resolved_root(&tmp);
        let (app, appimage, systemp) = installed_appimage(&root);
        let appdir_through_link = root.join("link").join("mnt");
        let appdir_resolved = root.join("mnt");
        let exe = appdir_resolved.join("usr").join("bin").join("loudnorm");
        let downloads = Downloads::release_file(LINUX_ASSET, &linux_tar_gz());
        let env = Env {
            appimage: Some(appimage.as_os_str()),
            appdir: Some(appdir_through_link.as_os_str()),
            appdir_resolved: Some(&appdir_resolved),
            ..env(Os::Linux, LINUX_TRIPLE, &exe, &systemp)
        };

        let result = install_release(&release_with(&[LINUX_ASSET, "SHA256SUMS.txt"]), &env, |url| downloads.fetch(url));

        assert_eq!(result.unwrap(), Target { path: appimage.clone(), item: "loudnorm.AppImage", kind: ItemKind::File });
        assert_eq!(fs::read(&appimage).unwrap(), b"new image");
        assert_eq!(fs::read(app.join(".loudnorm.AppImage.old")).unwrap(), b"old image");
        assert_eq!(paths_under(&app), [".loudnorm.AppImage.old", "loudnorm.AppImage"]);
    }

    #[test]
    fn install_release_on_macos_replaces_the_app_bundle_holding_the_exe() {
        let tmp = tempfile::tempdir().unwrap();
        let app = tmp.path().join("app");
        let bundle = app.join("loudnorm.app");
        fs::create_dir_all(exe_in_bundle(&bundle).parent().unwrap()).unwrap();
        fs::write(exe_in_bundle(&bundle), b"old binary").unwrap();
        let systemp = tmp.path().join("systemp");
        fs::create_dir(&systemp).unwrap();
        let (asset, top) = ("loudnorm-v0.5.0-aarch64-apple-darwin.zip", "loudnorm-v0.5.0-aarch64-apple-darwin");
        let data = archive(
            ArchiveKind::Zip,
            &[
                Entry::Dir(&format!("{top}/")),
                Entry::File(&format!("{top}/README.md"), b"readme", 0o644),
                Entry::Dir(&format!("{top}/loudnorm.app/")),
                Entry::Dir(&format!("{top}/loudnorm.app/Contents/")),
                Entry::File(&format!("{top}/loudnorm.app/Contents/Info.plist"), b"<plist/>", 0o644),
                Entry::Dir(&format!("{top}/loudnorm.app/Contents/MacOS/")),
                Entry::File(&format!("{top}/loudnorm.app/Contents/MacOS/loudnorm"), b"new binary", 0o755),
            ],
        );
        let downloads = Downloads::release_file(asset, &data);
        let exe = exe_in_bundle(&bundle);

        let result = install_release(&release_with(&[asset, "SHA256SUMS.txt"]), &env(Os::Mac, "aarch64-apple-darwin", &exe, &systemp), |url| {
            downloads.fetch(url)
        });

        assert_eq!(result.unwrap(), Target { path: bundle.clone(), item: "loudnorm.app", kind: ItemKind::Dir });
        assert_eq!(fs::read(exe_in_bundle(&bundle)).unwrap(), b"new binary");
        assert_eq!(fs::read(bundle.join("Contents").join("Info.plist")).unwrap(), b"<plist/>");
        assert_eq!(fs::read(exe_in_bundle(&app.join(".loudnorm.app.old"))).unwrap(), b"old binary");
        assert_eq!(
            paths_under(&app),
            [
                ".loudnorm.app.old",
                ".loudnorm.app.old/Contents",
                ".loudnorm.app.old/Contents/MacOS",
                ".loudnorm.app.old/Contents/MacOS/loudnorm",
                "loudnorm.app",
                "loudnorm.app/Contents",
                "loudnorm.app/Contents/Info.plist",
                "loudnorm.app/Contents/MacOS",
                "loudnorm.app/Contents/MacOS/loudnorm",
            ]
        );
    }

    #[test]
    fn install_release_fails_and_leaves_the_app_as_it_was_when_the_download_does_not_match_its_sha256() {
        let tmp = tempfile::tempdir().unwrap();
        let (app, exe, systemp) = installed_windows_exe(tmp.path());
        let data = windows_zip();
        let mut sums = sums_line(WINDOWS_ASSET, &data);
        let first = if sums.starts_with('0') { "1" } else { "0" };
        sums.replace_range(..1, first);
        let downloads = Downloads::new(&[(WINDOWS_ASSET, &data), ("SHA256SUMS.txt", sums.as_bytes())]);

        let result = install_release(&release_with(&[WINDOWS_ASSET, "SHA256SUMS.txt"]), &env(Os::Windows, WINDOWS_TRIPLE, &exe, &systemp), |url| {
            downloads.fetch(url)
        });

        assert!(result.is_err(), "{result:?}");
        assert!(error_text(&result).contains("ハッシュ（SHA-256）が一致しません"), "{result:?}");
        assert_eq!(fs::read(&exe).unwrap(), b"old exe");
        assert_eq!(paths_under(&app), ["loudnorm.exe"]);
    }

    #[test]
    fn install_release_fails_and_leaves_the_app_as_it_was_when_sha256sums_has_no_line_for_the_release_file() {
        let tmp = tempfile::tempdir().unwrap();
        let (app, exe, systemp) = installed_windows_exe(tmp.path());
        let data = windows_zip();
        let other_only = sums_line("loudnorm-v0.5.0-aarch64-pc-windows-msvc.zip", &data);
        let downloads = Downloads::new(&[(WINDOWS_ASSET, &data), ("SHA256SUMS.txt", other_only.as_bytes())]);

        let result = install_release(&release_with(&[WINDOWS_ASSET, "SHA256SUMS.txt"]), &env(Os::Windows, WINDOWS_TRIPLE, &exe, &systemp), |url| {
            downloads.fetch(url)
        });

        assert!(result.is_err(), "{result:?}");
        assert!(error_text(&result).contains(&format!("SHA256SUMS.txt に {WINDOWS_ASSET} のハッシュがありません")), "{result:?}");
        assert_eq!(fs::read(&exe).unwrap(), b"old exe");
        assert_eq!(paths_under(&app), ["loudnorm.exe"]);
    }

    #[test]
    fn install_release_fails_without_downloading_when_the_release_gives_no_download_url_for_the_release_file_or_the_sums() {
        let in_another_tag = format!("https://github.com/htsign/loudnorm/releases/download/v0.1.0/{WINDOWS_ASSET}");
        let sums_url = format!("{DOWNLOADS_V0_5_0}SHA256SUMS.txt");
        let asset_url = format!("{DOWNLOADS_V0_5_0}{WINDOWS_ASSET}");
        let no_asset = format!("リリースに {WINDOWS_ASSET} がありません");
        let no_sums = "リリースに SHA256SUMS.txt がありません".to_owned();
        let cases = [
            ("no release file", release_v0_5_0(&[("SHA256SUMS.txt", &sums_url)]), &no_asset),
            ("release file in another tag", release_v0_5_0(&[(WINDOWS_ASSET, &in_another_tag), ("SHA256SUMS.txt", &sums_url)]), &no_asset),
            ("no SHA256SUMS.txt", release_v0_5_0(&[(WINDOWS_ASSET, &asset_url)]), &no_sums),
        ];

        for (case, release, message) in cases {
            let tmp = tempfile::tempdir().unwrap();
            let (app, exe, systemp) = installed_windows_exe(tmp.path());
            let downloads = Downloads::release_file(WINDOWS_ASSET, &windows_zip());

            let result = install_release(&release, &env(Os::Windows, WINDOWS_TRIPLE, &exe, &systemp), |url| downloads.fetch(url));

            assert!(result.is_err(), "{case}: {result:?}");
            assert!(error_text(&result).contains(message.as_str()), "{case}: {result:?}");
            assert_eq!(downloads.asked(), Vec::<String>::new(), "{case}");
            assert_eq!(fs::read(&exe).unwrap(), b"old exe", "{case}");
            assert_eq!(paths_under(&app), ["loudnorm.exe"], "{case}");
        }
    }

    #[test]
    fn install_release_on_windows_fails_with_a_message_on_extracting_without_downloading_when_the_exe_runs_from_the_temp_folder() {
        let tmp = tempfile::tempdir().unwrap();
        let systemp = tmp.path().join("systemp");
        let opened_zip = systemp.join("Temp1_loudnorm-v0.4.2-x86_64-pc-windows-msvc.zip").join("loudnorm-v0.4.2-x86_64-pc-windows-msvc");
        fs::create_dir_all(&opened_zip).unwrap();
        let exe = opened_zip.join("loudnorm.exe");
        fs::write(&exe, b"old exe").unwrap();
        let downloads = Downloads::release_file(WINDOWS_ASSET, &windows_zip());

        let result = install_release(&release_with(&[WINDOWS_ASSET, "SHA256SUMS.txt"]), &env(Os::Windows, WINDOWS_TRIPLE, &exe, &systemp), |url| {
            downloads.fetch(url)
        });

        assert!(result.is_err(), "{result:?}");
        assert!(error_text(&result).contains("zip を展開せずに"), "{result:?}");
        assert_eq!(downloads.asked(), Vec::<String>::new());
        assert_eq!(fs::read(&exe).unwrap(), b"old exe");
    }

    #[test]
    fn install_release_fails_without_downloading_for_a_target_triple_with_no_release_file() {
        let tmp = tempfile::tempdir().unwrap();
        let (app, exe, systemp) = installed_windows_exe(tmp.path());
        let downloads = Downloads::release_file(WINDOWS_ASSET, &windows_zip());

        let result = install_release(&release_with(&[WINDOWS_ASSET, "SHA256SUMS.txt"]), &env(Os::Windows, "wasm32-unknown-unknown", &exe, &systemp), |url| {
            downloads.fetch(url)
        });

        assert!(result.is_err(), "{result:?}");
        assert!(error_text(&result).contains("この環境（wasm32-unknown-unknown）向けの配布ファイルがありません"), "{result:?}");
        assert_eq!(downloads.asked(), Vec::<String>::new());
        assert_eq!(paths_under(&app), ["loudnorm.exe"]);
    }

    #[test]
    fn install_release_fails_with_the_download_error_and_leaves_the_app_as_it_was_when_a_download_fails() {
        let tmp = tempfile::tempdir().unwrap();
        let (app, exe, systemp) = installed_windows_exe(tmp.path());

        let result = install_release(&release_with(&[WINDOWS_ASSET, "SHA256SUMS.txt"]), &env(Os::Windows, WINDOWS_TRIPLE, &exe, &systemp), |_| {
            Err(anyhow!("接続が切れました"))
        });

        assert!(result.is_err(), "{result:?}");
        assert!(error_text(&result).contains("接続が切れました"), "{result:?}");
        assert_eq!(fs::read(&exe).unwrap(), b"old exe");
        assert_eq!(paths_under(&app), ["loudnorm.exe"]);
    }

    #[test]
    fn install_release_fails_without_downloading_the_release_file_when_sha256sums_is_not_text() {
        let tmp = tempfile::tempdir().unwrap();
        let (app, exe, systemp) = installed_windows_exe(tmp.path());
        let downloads = Downloads::new(&[(WINDOWS_ASSET, &windows_zip()), ("SHA256SUMS.txt", &[0xff, 0xfe])]);

        let result = install_release(&release_with(&[WINDOWS_ASSET, "SHA256SUMS.txt"]), &env(Os::Windows, WINDOWS_TRIPLE, &exe, &systemp), |url| {
            downloads.fetch(url)
        });

        assert!(result.is_err(), "{result:?}");
        assert!(error_text(&result).contains("SHA256SUMS.txt を読めません"), "{result:?}");
        assert_eq!(downloads.asked(), [format!("{DOWNLOADS_V0_5_0}SHA256SUMS.txt")]);
        assert_eq!(fs::read(&exe).unwrap(), b"old exe");
        assert_eq!(paths_under(&app), ["loudnorm.exe"]);
    }

    #[test]
    fn install_release_fails_and_leaves_the_app_as_it_was_when_only_the_release_file_cannot_be_downloaded() {
        let tmp = tempfile::tempdir().unwrap();
        let (app, exe, systemp) = installed_windows_exe(tmp.path());
        let sums = sums_line(WINDOWS_ASSET, &windows_zip());
        let downloads = Downloads::new(&[("SHA256SUMS.txt", sums.as_bytes())]);

        let result = install_release(&release_with(&[WINDOWS_ASSET, "SHA256SUMS.txt"]), &env(Os::Windows, WINDOWS_TRIPLE, &exe, &systemp), |url| {
            downloads.fetch(url)
        });

        assert!(result.is_err(), "{result:?}");
        assert!(error_text(&result).contains(&format!("{WINDOWS_ASSET} をダウンロードできません")), "{result:?}");
        assert_eq!(downloads.asked(), [format!("{DOWNLOADS_V0_5_0}SHA256SUMS.txt"), format!("{DOWNLOADS_V0_5_0}{WINDOWS_ASSET}")]);
        assert_eq!(fs::read(&exe).unwrap(), b"old exe");
        assert_eq!(paths_under(&app), ["loudnorm.exe"]);
    }

    #[test]
    fn install_release_leaves_the_app_folder_as_it_is_until_the_downloads_are_done() {
        let tmp = tempfile::tempdir().unwrap();
        let (app, exe, systemp) = installed_windows_exe(tmp.path());
        let downloads = Downloads::release_file(WINDOWS_ASSET, &windows_zip());
        let seen = std::cell::RefCell::new(Vec::new());

        let result = install_release(&release_with(&[WINDOWS_ASSET, "SHA256SUMS.txt"]), &env(Os::Windows, WINDOWS_TRIPLE, &exe, &systemp), |url| {
            seen.borrow_mut().push(paths_under(&app));
            downloads.fetch(url)
        });

        result.unwrap();
        assert_eq!(seen.into_inner(), vec![vec!["loudnorm.exe".to_owned()]; 2]);
    }

    #[test]
    fn install_release_fails_without_downloading_when_the_app_folder_does_not_exist() {
        let tmp = tempfile::tempdir().unwrap();
        let systemp = tmp.path().join("systemp");
        fs::create_dir(&systemp).unwrap();
        let exe = tmp.path().join("missing").join("loudnorm.exe");
        let downloads = Downloads::release_file(WINDOWS_ASSET, &windows_zip());

        let result = install_release(&release_with(&[WINDOWS_ASSET, "SHA256SUMS.txt"]), &env(Os::Windows, WINDOWS_TRIPLE, &exe, &systemp), |url| {
            downloads.fetch(url)
        });

        assert!(result.is_err(), "{result:?}");
        assert!(error_text(&result).contains("展開用のフォルダを作れません"), "{result:?}");
        assert_eq!(downloads.asked(), Vec::<String>::new());
    }

    #[test]
    fn install_release_on_linux_fails_without_downloading_when_neither_appdir_holds_the_exe() {
        let tmp = tempfile::tempdir().unwrap();
        let (app, appimage, systemp) = installed_appimage(tmp.path());
        let exe = tmp.path().join("elsewhere").join("loudnorm");
        let (appdir, appdir_resolved) = (tmp.path().join("mnt"), tmp.path().join("real-mnt"));
        let downloads = Downloads::release_file(LINUX_ASSET, &linux_tar_gz());
        let env = Env {
            appimage: Some(appimage.as_os_str()),
            appdir: Some(appdir.as_os_str()),
            appdir_resolved: Some(&appdir_resolved),
            ..env(Os::Linux, LINUX_TRIPLE, &exe, &systemp)
        };

        let result = install_release(&release_with(&[LINUX_ASSET, "SHA256SUMS.txt"]), &env, |url| downloads.fetch(url));

        assert!(result.is_err(), "{result:?}");
        assert!(error_text(&result).contains("AppImage から起動していない"), "{result:?}");
        assert_eq!(downloads.asked(), Vec::<String>::new());
        assert_eq!(fs::read(&appimage).unwrap(), b"old image");
        assert_eq!(paths_under(&app), ["loudnorm.AppImage"]);
    }

    #[test]
    fn install_release_on_windows_fails_without_downloading_when_the_exe_runs_from_the_temp_folder_that_could_only_be_given_unresolved() {
        let tmp = tempfile::tempdir().unwrap();
        let (app, exe, systemp) = installed_windows_exe(tmp.path());
        let unresolved = systemp.join("Temp1_loudnorm-v0.4.2-x86_64-pc-windows-msvc.zip").join("loudnorm.exe");
        let downloads = Downloads::release_file(WINDOWS_ASSET, &windows_zip());
        let env = Env { current_exe_unresolved: &unresolved, ..env(Os::Windows, WINDOWS_TRIPLE, &exe, &systemp) };

        let result = install_release(&release_with(&[WINDOWS_ASSET, "SHA256SUMS.txt"]), &env, |url| downloads.fetch(url));

        assert!(result.is_err(), "{result:?}");
        assert!(error_text(&result).contains("zip を展開せずに"), "{result:?}");
        assert_eq!(downloads.asked(), Vec::<String>::new());
        assert_eq!(fs::read(&exe).unwrap(), b"old exe");
        assert_eq!(paths_under(&app), ["loudnorm.exe"]);
    }

    #[cfg(unix)]
    #[test]
    fn install_release_on_linux_replaces_the_file_an_appimage_link_points_to_and_leaves_the_link() {
        let tmp = tempfile::tempdir().unwrap();
        let (app, appimage, systemp) = installed_appimage(tmp.path());
        let links = tmp.path().join("links");
        fs::create_dir(&links).unwrap();
        let link = links.join("loudnorm.AppImage");
        std::os::unix::fs::symlink(&appimage, &link).unwrap();
        let appdir = tmp.path().join("mnt");
        let exe = appdir.join("usr").join("bin").join("loudnorm");
        let downloads = Downloads::release_file(LINUX_ASSET, &linux_tar_gz());
        let env = Env { appimage: Some(link.as_os_str()), appdir: Some(appdir.as_os_str()), ..env(Os::Linux, LINUX_TRIPLE, &exe, &systemp) };

        let result = install_release(&release_with(&[LINUX_ASSET, "SHA256SUMS.txt"]), &env, |url| downloads.fetch(url));

        let real = fs::canonicalize(&appimage).unwrap();
        assert_eq!(result.unwrap(), Target { path: real, item: "loudnorm.AppImage", kind: ItemKind::File });
        assert_eq!(fs::read(&appimage).unwrap(), b"new image");
        assert_eq!(fs::read(app.join(".loudnorm.AppImage.old")).unwrap(), b"old image");
        assert_eq!(fs::read_link(&link).unwrap(), appimage);
        assert_eq!(paths_under(&links), ["loudnorm.AppImage"]);
    }

    #[test]
    fn resolved_appdir_is_none_for_a_relative_appdir() {
        let resolved = resolved_appdir(Some(OsStr::new(".")));

        assert_eq!(resolved, None);
    }

    #[test]
    fn resolved_appdir_is_none_without_appdir() {
        let resolved = resolved_appdir(None);

        assert_eq!(resolved, None);
    }

    #[cfg(unix)]
    #[test]
    fn resolved_appdir_follows_the_links_of_an_absolute_appdir() {
        let tmp = tempfile::tempdir().unwrap();
        let real = tmp.path().join("real");
        fs::create_dir(&real).unwrap();
        let link = tmp.path().join("link");
        std::os::unix::fs::symlink(&real, &link).unwrap();

        let resolved = resolved_appdir(Some(link.as_os_str()));

        assert_eq!(resolved, Some(fs::canonicalize(&real).unwrap()));
    }
}
