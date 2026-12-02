use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::{self, BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime};

use anyhow::{Context, Result, bail};
use flate2::Compression;
use flate2::bufread::DeflateDecoder;
use flate2::write::DeflateEncoder;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use windows::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_SHARE_DELETE, FILE_SHARE_READ, MOVE_FILE_FLAGS, MoveFileExW,
};
use windows::core::HSTRING;

mod msime;
mod sys;
mod word;

const MAGIC: &[u8; 16] = b"KARUKAN-SETUP-01";
const FOOTER: u64 = 16 + 8 + 32;
const MAX_PAYLOAD_SIZE: u64 = 4 * 1024 * 1024 * 1024;
const MAX_ENTRY_NAME: u32 = 4 * 32767; // UTF-8 bytes for a Windows path
const VERSION: &str = env!("CARGO_PKG_VERSION");
const LOADER: &str = "karukan_tsf.dll";
const SETUP_EXE: &str = "karukan-setup.exe";
const MANIFEST: &str = "install.json";

/// Files of the payload the installer never replaces once they exist (the user may have edited them).
const KEEP_IF_PRESENT: &[&str] = &["config/config.toml"];

#[derive(Default)]
struct Opts {
    dir: Option<PathBuf>,
    no_register: bool,
    quiet: bool,
    uninstall: bool,
    delete_data: bool,
    pack: Option<(PathBuf, PathBuf)>,
    /// `--word`: the word registration window, prefilled
    word: Option<(String, String)>,
    /// `--import FILE` / `--import-msime` (`None` inside): words into it, no window
    import: Option<Option<PathBuf>>,
}

fn parse_args() -> Result<Opts> {
    let mut o = Opts::default();
    let mut it = std::env::args().skip(1);
    while let Some(a) = it.next() {
        match a.as_str() {
            "--dir" => o.dir = Some(PathBuf::from(it.next().context("--dir needs a path")?)),
            "--no-register" => o.no_register = true,
            "--quiet" => o.quiet = true,
            "--uninstall" => o.uninstall = true,
            "--delete-data" => o.delete_data = true,
            "--word" => {
                o.word.get_or_insert_default();
            }
            "--reading" => {
                o.word.get_or_insert_default().0 = it.next().unwrap_or_default();
            }
            "--surface" => {
                o.word.get_or_insert_default().1 = it.next().unwrap_or_default();
            }
            "--import" => {
                o.import = Some(Some(PathBuf::from(
                    it.next().context("--import needs a file")?,
                )))
            }
            "--import-msime" => o.import = Some(None),
            "pack" => {
                let stage = PathBuf::from(it.next().context("pack STAGE_DIR -o OUT.exe")?);
                if it.next().as_deref() != Some("-o") {
                    bail!("pack STAGE_DIR -o OUT.exe");
                }
                o.pack = Some((
                    stage,
                    PathBuf::from(it.next().context("pack needs -o OUT.exe")?),
                ));
            }
            other => bail!("unknown argument: {other}"),
        }
    }
    Ok(o)
}

pub fn main() -> i32 {
    let o = match parse_args() {
        Ok(o) => o,
        Err(e) => {
            sys::message("karukan", &format!("{e:#}"), true);
            return 2;
        }
    };
    if o.word.is_some() || o.import.is_some() {
        // registered beside this exe: the install folder
        let Some(install) = std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(Path::to_path_buf))
        else {
            return 2;
        };
        if let Some(source) = &o.import {
            return word::run_import(&install, source.as_deref());
        }
        let (reading, surface) = o.word.unwrap_or_default();
        return word::run(&install, &reading, &surface);
    }
    let quiet = o.quiet || o.pack.is_some();
    let r = if let Some((stage, out)) = &o.pack {
        pack(stage, out)
    } else if o.uninstall {
        uninstall(&o)
    } else {
        install(&o)
    };
    match r {
        Ok(Some(msg)) => {
            if quiet {
                println!("{msg}");
            } else {
                sys::message("karukan", &msg, false);
            }
            0
        }
        Ok(None) => 1, // cancelled
        Err(e) => {
            if quiet {
                eprintln!("{e:#}");
            } else {
                sys::message("karukan", &format!("{e:#}"), true);
            }
            2
        }
    }
}

// ---------------------------------------------------------------- payload

/// Appends the files under `stage` to a copy of this exe.
fn pack(stage: &Path, out: &Path) -> Result<Option<String>> {
    let me = std::env::current_exe()?;
    let mut source = open_payload(&me)?;
    // the bare program: this exe without any payload it may carry
    let exe_len = match payload_span(&mut source)? {
        Some(span) => span.offset,
        None => source.metadata()?.len(),
    };
    source.rewind()?;
    let mut files = Vec::new();
    collect(stage, stage, &mut files)?;
    files.sort();
    if files.is_empty() {
        bail!("{}: nothing to pack", stage.display());
    }
    let parent = out
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let (tmp, file) = TempFile::create(parent, ".karukan-setup.tmp")?;
    {
        let mut w = BufWriter::new(file);
        ensure_copy(&mut (&mut source).take(exe_len), &mut w, exe_len)?;
        w.flush()?;
        let mut hashed = HashWriter {
            inner: w,
            sha: Sha256::new(),
            len: 0,
        };
        {
            let mut z = DeflateEncoder::new(&mut hashed, Compression::default());
            let mut remaining = MAX_PAYLOAD_SIZE;
            for rel in &files {
                let path = stage.join(rel);
                let mut file = File::open(&path)?;
                let size = file.metadata()?.len();
                let name = rel.as_bytes();
                let n = u32::try_from(name.len())?;
                check_entry_name(n, rel)?;
                reserve_entry(&mut remaining, n, size)?;
                z.write_all(&n.to_le_bytes())?;
                z.write_all(name)?;
                z.write_all(&size.to_le_bytes())?;
                ensure_copy(&mut (&mut file).take(size), &mut z, size)?;
            }
            z.write_all(&0u32.to_le_bytes())?;
            z.finish()?;
        }
        let (mut w, sha, len) = (hashed.inner, hashed.sha.finalize(), hashed.len);
        if len > MAX_PAYLOAD_SIZE {
            bail!("compressed payload exceeds {MAX_PAYLOAD_SIZE} bytes");
        }
        w.write_all(MAGIC)?;
        w.write_all(&len.to_le_bytes())?;
        w.write_all(&sha)?;
        w.flush()?;
    }
    patient(|| out.display().to_string(), || fs::rename(&tmp.0, out))?;
    Ok(Some(format!(
        "{}: {} files, {} MB",
        out.display(),
        files.len(),
        fs::metadata(out)?.len() >> 20
    )))
}

fn collect(root: &Path, dir: &Path, out: &mut Vec<String>) -> Result<()> {
    for e in fs::read_dir(dir)? {
        let p = e?.path();
        if p.is_dir() {
            collect(root, &p, out)?;
        } else {
            let rel = p.strip_prefix(root)?.to_string_lossy().replace('\\', "/");
            out.push(rel);
        }
    }
    Ok(())
}

struct HashWriter<W: Write> {
    inner: W,
    sha: Sha256,
    len: u64,
}

impl<W: Write> Write for HashWriter<W> {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        let n = self.inner.write(b)?;
        self.sha.update(&b[..n]);
        self.len += n as u64;
        Ok(n)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.inner.flush()
    }
}

struct PayloadSpan {
    offset: u64,
    len: u64,
    hash: [u8; 32],
}

fn open_payload(exe: &Path) -> io::Result<File> {
    File::options()
        .read(true)
        .share_mode((FILE_SHARE_READ | FILE_SHARE_DELETE).0)
        .open(exe)
}

fn payload_span(f: &mut File) -> Result<Option<PayloadSpan>> {
    let total = f.metadata()?.len();
    let Some(end) = total.checked_sub(FOOTER) else {
        return Ok(None);
    };
    f.seek(SeekFrom::Start(end))?;
    let mut foot = [0u8; FOOTER as usize];
    f.read_exact(&mut foot)?;
    if &foot[..16] != MAGIC {
        return Ok(None);
    }
    let len = u64::from_le_bytes(foot[16..24].try_into().unwrap());
    let Some(offset) = end.checked_sub(len).filter(|&offset| offset != 0) else {
        bail!("インストーラーが壊れています。ダウンロードし直してください。");
    };
    if !(1..=MAX_PAYLOAD_SIZE).contains(&len) {
        bail!("invalid compressed payload size: {len}");
    }
    Ok(Some(PayloadSpan {
        offset,
        len,
        hash: foot[24..].try_into().unwrap(),
    }))
}

fn valid_relative_path(name: &str) -> bool {
    name.split('/').all(|part| {
        if part.is_empty()
            || part.ends_with(['.', ' '])
            || part.chars().any(|c| c < ' ' || r#"\:<>"|?*"#.contains(c))
        {
            return false;
        }
        let stem = part
            .split('.')
            .next()
            .unwrap_or("")
            .trim_end()
            .to_ascii_uppercase();
        !matches!(
            stem.as_str(),
            "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
        ) && !stem
            .strip_prefix("COM")
            .or_else(|| stem.strip_prefix("LPT"))
            .is_some_and(|n| {
                matches!(
                    n,
                    "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
                )
            })
    })
}

fn check_entry_name(n: u32, name: &str) -> Result<()> {
    if n > MAX_ENTRY_NAME || !valid_relative_path(name) {
        bail!("invalid payload path: {name:?}");
    }
    Ok(())
}

fn reserve_entry(remaining: &mut u64, name_len: u32, size: u64) -> Result<()> {
    *remaining = remaining
        .checked_sub(4 + u64::from(name_len) + 8)
        .and_then(|budget| budget.checked_sub(size))
        .filter(|&budget| budget >= 4) // the end marker
        .context("expanded payload exceeds its size limit")?;
    Ok(())
}

fn ensure_copy(
    reader: &mut (impl Read + ?Sized),
    writer: &mut impl Write,
    size: u64,
) -> io::Result<()> {
    if io::copy(reader, writer)? != size {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "truncated payload",
        ));
    }
    Ok(())
}

/// Verify the hash and validate the entire stream before invoking the installer.
fn read_payload(
    f: &mut File,
    span: &PayloadSpan,
    each: impl FnMut(&str, u64, &mut dyn Read) -> Result<()>,
) -> Result<()> {
    f.seek(SeekFrom::Start(span.offset))?;
    let mut compressed = (&mut *f).take(span.len);
    if sha256_of(&mut compressed)? != span.hash || compressed.limit() != 0 {
        bail!("インストーラーが壊れています。ダウンロードし直してください。");
    }
    visit_payload(f, span, |_, _, _| Ok(()))?;
    visit_payload(f, span, each)
}

fn visit_payload(
    f: &mut File,
    span: &PayloadSpan,
    mut each: impl FnMut(&str, u64, &mut dyn Read) -> Result<()>,
) -> Result<()> {
    f.seek(SeekFrom::Start(span.offset))?;
    let mut z = DeflateDecoder::new(BufReader::new(f.take(span.len)));
    let mut remaining = MAX_PAYLOAD_SIZE;
    loop {
        let mut n = [0u8; 4];
        z.read_exact(&mut n)?;
        let n = u32::from_le_bytes(n);
        if n == 0 {
            if z.read(&mut [0])? != 0 || z.total_in() != span.len {
                bail!("unexpected data after the payload end marker");
            }
            return Ok(());
        }
        if n > MAX_ENTRY_NAME {
            bail!("invalid payload path length: {n}");
        }
        let mut name = vec![0u8; n as usize];
        z.read_exact(&mut name)?;
        let name = String::from_utf8(name)?;
        check_entry_name(n, &name)?;
        let mut size = [0u8; 8];
        z.read_exact(&mut size)?;
        let size = u64::from_le_bytes(size);
        reserve_entry(&mut remaining, n, size)?;
        let mut body = (&mut z).take(size);
        each(&name, size, &mut body)?;
        let unread = body.limit();
        ensure_copy(&mut body, &mut io::sink(), unread)?;
    }
}

// ---------------------------------------------------------------- install / update

#[derive(Serialize, Deserialize, Default)]
struct Manifest {
    version: String,
    /// path -> sha256 of every file the installer put there
    files: BTreeMap<String, String>,
}

fn load_manifest(dir: &Path) -> Option<Manifest> {
    serde_json::from_slice(&fs::read(dir.join(MANIFEST)).ok()?).ok()
}

fn version_key(v: &str) -> Vec<u64> {
    v.split('.').map(|p| p.parse().unwrap_or(0)).collect()
}

fn default_dir() -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    base.join("Programs").join("karukan")
}

/// An existing install: the Apps entry, else the folder of the registered loader DLL.
fn existing_dir() -> Option<PathBuf> {
    if let Some(d) = sys::app_install_location()
        && d.join(LOADER).is_file()
    {
        return Some(d);
    }
    sys::com_server_path()
        .and_then(|p| p.parent().map(Path::to_path_buf))
        .filter(|d| d.join(LOADER).is_file())
}

fn install(o: &Opts) -> Result<Option<String>> {
    let me = std::env::current_exe()?;
    let mut source = open_payload(&me)?;
    let span =
        payload_span(&mut source)?.context("this exe carries no files (build one with `pack`)")?;
    let found = if o.dir.is_some() {
        None
    } else {
        existing_dir()
    };
    let mut dir = o
        .dir
        .clone()
        .or_else(|| found.clone())
        .unwrap_or_else(default_dir);
    let old = load_manifest(&dir);
    let old_version = old
        .as_ref()
        .map(|m| m.version.clone())
        .or_else(|| found.as_ref().map(|_| "?".into()));
    if let Some(m) = &old
        && version_key(&m.version) > version_key(VERSION)
    {
        bail!(
            "karukan {} が入っています(このインストーラーは {VERSION})。",
            m.version
        );
    }
    if !o.quiet {
        let update = old_version.is_some() || dir.join(LOADER).is_file();
        match sys::confirm_install(VERSION, old_version.as_deref(), &dir, !update) {
            sys::Choice::Go => {}
            sys::Choice::Cancel => return Ok(None),
            sys::Choice::Change => match sys::pick_folder()? {
                Some(d) => {
                    dir = if d
                        .file_name()
                        .is_some_and(|n| n.eq_ignore_ascii_case("karukan"))
                    {
                        d
                    } else {
                        d.join("karukan")
                    };
                    if !sys::confirm_go(VERSION, &dir) {
                        return Ok(None);
                    }
                }
                None => return Ok(None),
            },
        }
    }
    fs::create_dir_all(&dir).with_context(|| dir.display().to_string())?;
    let loader_before = hash_file(&dir.join(LOADER)).ok();
    let mut owned = BTreeMap::new();
    let old_files: BTreeMap<String, String> = old.map(|m| m.files).unwrap_or_default();
    read_payload(&mut source, &span, |rel, size, body| {
        let target = entry_path(&dir, rel)?;
        if KEEP_IF_PRESENT.contains(&rel) && target.exists() {
            // still ours to list (or a later update would take it for a file that left the payload)
            owned.insert(
                rel.to_string(),
                old_files.get(rel).cloned().unwrap_or_default(),
            );
            return Ok(());
        }
        let parent = target.parent().context("payload path has no parent")?;
        fs::create_dir_all(parent).with_context(|| parent.display().to_string())?;
        let (tmp, file) = TempFile::create(parent, ".karukan-setup.tmp")?;
        let sha = {
            let mut w = HashWriter {
                inner: BufWriter::new(file),
                sha: Sha256::new(),
                len: 0,
            };
            ensure_copy(body, &mut w, size)?;
            w.flush()?;
            hex(&w.sha.finalize())
        };
        owned.insert(rel.to_string(), sha.clone());
        if target.is_file() && hash_file(&target).ok().as_deref() == Some(sha.as_str()) {
            return Ok(());
        }
        replace(&tmp.0, &target).with_context(|| format!("could not place {}", target.display()))
    })?;
    // what the previous version owned and this one does not (old models, old implementation DLLs)
    for (rel, hash) in old_files {
        if !owned.contains_key(&rel)
            && entry_path(&dir, &rel)
                .and_then(|p| remove_or_aside(&p))
                .is_err()
        {
            // Keep tracking files that could not be removed so the next run can retry.
            owned.insert(rel, hash);
        }
    }
    sweep_aside(&dir, &owned);
    // apps in an AppContainer (Start search, Settings) read the DLLs and models; nothing gets write access
    let _ = sys::run_hidden(
        "icacls.exe",
        &[
            &dir.to_string_lossy(),
            "/grant",
            "*S-1-15-2-1:(OI)(CI)(RX)",
            "/Q",
        ],
    );
    // The shared server runs with an ordinary user's rights whoever starts it, an
    // elevated app included (a process starts at the lower of its parent's level and
    // its exe's label), so elevated and ordinary apps share one server.
    let _ = sys::run_hidden(
        "icacls.exe",
        &[
            &dir.join("karukan-imserver.exe").to_string_lossy(),
            "/setintegritylevel",
            "medium",
            "/Q",
        ],
    );
    // the uninstaller: this exe without its payload
    let dst = entry_path(&dir, SETUP_EXE)?;
    if dst != me {
        let (tmp, mut file) = TempFile::create(&dir, ".karukan-setup.tmp")?;
        source.rewind()?;
        ensure_copy(&mut (&mut source).take(span.offset), &mut file, span.offset)?;
        drop(file);
        replace(&tmp.0, &dst)?;
    }
    let manifest = Manifest {
        version: VERSION.into(),
        files: owned,
    };
    let manifest_path = entry_path(&dir, MANIFEST)?;
    let (tmp, mut file) = TempFile::create(&dir, ".karukan-setup.tmp")?;
    file.write_all(&serde_json::to_vec_pretty(&manifest)?)?;
    drop(file);
    patient(
        || manifest_path.display().to_string(),
        || fs::rename(&tmp.0, &manifest_path),
    )?;
    let size_kb = manifest
        .files
        .keys()
        .filter_map(|r| fs::metadata(dir.join(r)).ok())
        .map(|m| m.len())
        .sum::<u64>()
        >> 10;

    let mut warning = None;
    if !o.no_register {
        let loader = dir.join(LOADER);
        let registered = sys::com_server_path();
        let same_path = registered.as_ref().is_some_and(|p| p.eq(&loader));
        if !same_path || loader_before.as_deref() != hash_file(&loader).ok().as_deref() {
            sys::regsvr32(&loader, false).context("regsvr32")?;
        }
        sys::install_layout_or_tip(true).context("入力方式の一覧")?;
        // only the Settings > Apps entry: typing works without it, so a refusal is reported, not fatal
        // (seen on one Windows 11 PC: the key denied to this exe and to processes it starts)
        if let Err(e) = sys::write_app_entry(&dir, VERSION, size_kb) {
            warning = Some(format!(
                "設定 > アプリに登録できませんでした({e})。外すときは {} --uninstall",
                dir.join(SETUP_EXE).display()
            ));
        }
    }
    // running servers swap themselves for the new one at the next composition
    let stamp_file = dir.join("data").join("user_english.txt");
    if stamp_file.is_file() {
        let _ = File::options()
            .write(true)
            .open(&stamp_file)
            .and_then(|f| f.set_modified(SystemTime::now()));
    }
    let done = match old_version {
        Some(v) if v == VERSION || v == "?" => format!("karukan {VERSION} を入れ直しました。"),
        Some(v) => format!("karukan を {v} から {VERSION} に更新しました。"),
        None => format!("karukan {VERSION} を入れました。Win+Space で選べます。"),
    };
    Ok(Some(match warning {
        Some(w) => format!(
            "{done}
{w}"
        ),
        None => done,
    }))
}

/// Reject an existing junction or symlink anywhere below the chosen install root.
fn entry_path(dir: &Path, rel: &str) -> Result<PathBuf> {
    if !valid_relative_path(rel) {
        bail!("invalid install path: {rel:?}");
    }
    let mut path = dir.to_path_buf();
    for part in rel.split('/') {
        path.push(part);
        match fs::symlink_metadata(&path) {
            Ok(m) if is_reparse_point(&m) => bail!("reparse point at {}", path.display()),
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e).with_context(|| path.display().to_string()),
        }
    }
    Ok(path)
}

fn is_reparse_point(m: &fs::Metadata) -> bool {
    m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0
}

struct TempFile(PathBuf);

impl TempFile {
    fn create(dir: &Path, prefix: &str) -> io::Result<(Self, File)> {
        loop {
            let path = dir.join(format!("{prefix}-{}", unique_stamp()));
            match File::create_new(&path) {
                Ok(file) => return Ok((Self(path), file)),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e),
            }
        }
    }
}

impl Drop for TempFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

/// Atomically replace a file if Windows allows it. A mapped executable can
/// sometimes be moved aside even when it cannot be replaced directly.
fn replace(tmp: &Path, target: &Path) -> Result<()> {
    match fs::rename(tmp, target) {
        Ok(()) => return Ok(()),
        Err(e) if retryable(&e) => {
            if !fs::symlink_metadata(target).is_ok_and(|m| m.is_file() && !is_reparse_point(&m)) {
                return patient(|| target.display().to_string(), || fs::rename(tmp, target));
            }
        }
        Err(e) => return Err(e.into()),
    }
    let backup = match move_aside(target, target, "karukan-backup") {
        Ok(path) => path,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            return patient(
                || target.display().to_string(),
                || rename_noreplace(tmp, target),
            );
        }
        Err(e) => return Err(e).with_context(|| target.display().to_string()),
    };
    if let Err(e) = patient(
        || target.display().to_string(),
        || rename_noreplace(tmp, target),
    ) {
        return match retry_fs(|| rename_noreplace(&backup, target)) {
            Ok(()) => Err(e),
            Err(restore) => Err(e.context(format!(
                "could not restore {} ({restore}); the original is at {}",
                target.display(),
                backup.display()
            ))),
        };
    }
    if fs::remove_file(&backup).is_err() {
        // Only completed replacements are eligible for sweeping.
        let _ = move_aside(&backup, target, "karukan-old");
    }
    Ok(())
}

/// A file operation that a virus scanner or the indexer may hold for a moment (access denied, sharing
/// violation, lock violation): tried again for up to 3 s.
fn patient<T>(what: impl FnOnce() -> String, f: impl FnMut() -> io::Result<T>) -> Result<T> {
    retry_fs(f).with_context(what)
}

fn retryable(e: &io::Error) -> bool {
    matches!(e.raw_os_error(), Some(5 | 32 | 33))
}

fn retry_fs<T>(mut f: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    for _ in 0..30 {
        match f() {
            Err(e) if retryable(&e) => std::thread::sleep(Duration::from_millis(100)),
            result => return result,
        }
    }
    f()
}

fn rename_noreplace(from: &Path, to: &Path) -> io::Result<()> {
    let parent = from.parent().ok_or(io::ErrorKind::InvalidInput)?;
    debug_assert_eq!(Some(parent), to.parent());
    let parent = if parent.as_os_str().is_empty() {
        Path::new(".")
    } else {
        parent
    };
    let dir = parent.canonicalize()?;
    let from = dir.join(from.file_name().ok_or(io::ErrorKind::InvalidInput)?);
    let to = dir.join(to.file_name().ok_or(io::ErrorKind::InvalidInput)?);
    unsafe {
        MoveFileExW(
            &HSTRING::from(from.as_os_str()),
            &HSTRING::from(to.as_os_str()),
            MOVE_FILE_FLAGS(0),
        )
    }
    .map_err(|e| {
        let code = e.code().0 as u32;
        if code >> 16 == 0x8007 {
            io::Error::from_raw_os_error((code & 0xffff) as i32)
        } else {
            io::Error::other(e)
        }
    })
}

fn move_aside(source: &Path, target: &Path, kind: &str) -> io::Result<PathBuf> {
    loop {
        let mut name = target
            .file_name()
            .ok_or(io::ErrorKind::InvalidInput)?
            .to_os_string();
        name.push(format!(".{kind}{}", unique_stamp()));
        let aside = target.with_file_name(name);
        match retry_fs(|| rename_noreplace(source, &aside)) {
            Ok(()) => return Ok(aside),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
}

fn remove_or_aside(p: &Path) -> Result<()> {
    let context = || p.display().to_string();
    match fs::remove_file(p) {
        Ok(()) => return Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) if retryable(&e) => {
            if !fs::symlink_metadata(p).is_ok_and(|m| m.is_file() && !is_reparse_point(&m)) {
                return Err(e).with_context(context);
            }
        }
        Err(e) => return Err(e).with_context(context),
    }
    match move_aside(p, p, "karukan-old") {
        Ok(_) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e).with_context(context),
    }
}

/// Files renamed aside by earlier updates that nothing holds any more.
fn sweep_aside(dir: &Path, owned: &BTreeMap<String, String>) {
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(rd) = fs::read_dir(&d) else { continue };
        for e in rd.flatten() {
            let Ok(m) = e.metadata() else { continue };
            if is_reparse_point(&m) {
                continue;
            }
            let p = e.path();
            if m.is_dir() {
                stack.push(p);
            } else if m.is_file() {
                let name = e.file_name();
                if let Some((base, legacy)) = aside_base(&name.to_string_lossy())
                    && let Ok(rel) = p.strip_prefix(dir)
                    && !owned.contains_key(&rel.to_string_lossy().replace('\\', "/"))
                    && (!legacy
                        || owned.contains_key(
                            &rel.with_file_name(base)
                                .to_string_lossy()
                                .replace('\\', "/"),
                        ))
                {
                    let _ = fs::remove_file(&p);
                }
            }
        }
    }
}

fn aside_base(name: &str) -> Option<(&str, bool)> {
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    if let Some((base, stamp)) = name.rsplit_once(".karukan-old")
        && stamp.split('-').count() == 3
        && stamp.split('-').all(digits)
    {
        return Some((base, false));
    }
    // Legacy suffixes can coincide with user files. Require a known original.
    [".old", ".new"].into_iter().find_map(|marker| {
        let (base, stamp) = name.rsplit_once(marker)?;
        digits(stamp).then_some((base, true))
    })
}

fn unique_stamp() -> String {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let seconds = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    format!(
        "{seconds}-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    )
}

fn sha256_of(r: &mut impl Read) -> Result<[u8; 32]> {
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 1 << 16];
    loop {
        let n = r.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(h.finalize().into())
}

fn hash_file(p: &Path) -> Result<String> {
    Ok(hex(&sha256_of(&mut File::open(p)?)?))
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

// ---------------------------------------------------------------- uninstall

fn uninstall(o: &Opts) -> Result<Option<String>> {
    let me = std::env::current_exe()?;
    let dir = match &o.dir {
        Some(d) => d.clone(),
        None => existing_dir()
            .or_else(|| sys::app_install_location().filter(|d| d.join(MANIFEST).is_file()))
            .or_else(|| me.parent().map(Path::to_path_buf))
            .context("karukan は入っていません。")?,
    };
    let manifest = load_manifest(&dir)
        .context("このフォルダはインストーラーで入れたものではありません(install.json がない)。")?;
    let mut delete_data = o.delete_data;
    if !o.quiet {
        match sys::confirm_uninstall(&dir) {
            None => return Ok(None),
            Some(d) => delete_data = d,
        }
    }
    if !o.no_register {
        sys::install_layout_or_tip(false)?;
        let loader = dir.join(LOADER);
        if sys::com_server_path().is_some_and(|p| p == loader) {
            sys::regsvr32(&loader, true)?;
        }
    }
    // the shared server outlives the apps: stop it so its files can go
    sys::stop_servers(&dir);
    let mut left = BTreeSet::new();
    for rel in manifest.files.keys() {
        if !delete_data && KEEP_IF_PRESENT.contains(&rel.as_str()) {
            continue; // the settings stay unless asked
        }
        if entry_path(&dir, rel)
            .and_then(|p| remove_or_aside(&p))
            .is_err()
        {
            left.insert(rel.clone());
        }
    }
    if delete_data {
        for d in ["data", "config"] {
            if retry_fs(|| fs::remove_dir_all(dir.join(d)))
                .is_err_and(|e| e.kind() != io::ErrorKind::NotFound)
            {
                left.insert(d.to_string());
            }
        }
    }
    sweep_aside(&dir, &manifest.files);
    if left.is_empty()
        && retry_fs(|| fs::remove_file(dir.join(MANIFEST)))
            .is_err_and(|e| e.kind() != io::ErrorKind::NotFound)
    {
        left.insert(MANIFEST.to_string());
    }
    if left.is_empty() {
        if !o.no_register {
            sys::delete_app_entry();
        }
        remove_empty_dirs(&dir);
        // This exe cannot delete itself until it exits.
        if me.parent() == Some(dir.as_path()) {
            sys::spawn_self_cleanup(&me, &dir)?;
        }
    }
    let kept = if delete_data {
        ""
    } else {
        "学習と設定は残しました。"
    };
    Ok(Some(if left.is_empty() {
        format!("karukan を外しました。{kept}")
    } else {
        format!(
            "一部のファイルを削除できませんでした。{kept}アプリを閉じてからアンインストールをやり直してください({})。",
            dir.display()
        )
    }))
}

fn remove_empty_dirs(dir: &Path) {
    if let Ok(rd) = fs::read_dir(dir) {
        for e in rd.flatten() {
            if e.metadata()
                .is_ok_and(|m| m.is_dir() && !is_reparse_point(&m))
            {
                remove_empty_dirs(&e.path());
            }
        }
    }
    let _ = fs::remove_dir(dir);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aside_names() {
        assert_eq!(
            aside_base("karukan-imserver.exe.old1795259494"),
            Some(("karukan-imserver.exe", true))
        );
        assert_eq!(
            aside_base("dict.bin.new1795259494"),
            Some(("dict.bin", true))
        );
        assert_eq!(
            aside_base("dict.bin.karukan-old1795259494-42-0"),
            Some(("dict.bin", false))
        );
        assert_eq!(aside_base("dict.bin.karukan-backup1795259494-42-0"), None);
        assert_eq!(aside_base("karukan-imserver.exe"), None);
        assert_eq!(aside_base("old.txt"), None);
        assert_eq!(aside_base("x.old"), None);
    }

    fn test_payload(raw: &[u8], len_override: Option<u64>) -> (TempFile, File) {
        let mut z = DeflateEncoder::new(Vec::new(), Compression::default());
        z.write_all(raw).unwrap();
        let compressed = z.finish().unwrap();
        let len = len_override.unwrap_or(compressed.len() as u64);
        let (tmp, mut file) =
            TempFile::create(&std::env::temp_dir(), "karukan-payload-test").unwrap();
        file.write_all(b"MZ").unwrap();
        file.write_all(&compressed).unwrap();
        file.write_all(MAGIC).unwrap();
        file.write_all(&len.to_le_bytes()).unwrap();
        file.write_all(&Sha256::digest(&compressed)).unwrap();
        drop(file);
        let file = open_payload(&tmp.0).unwrap();
        (tmp, file)
    }

    fn entry(out: &mut Vec<u8>, name: &str, size: u64, body: &[u8]) {
        out.extend((name.len() as u32).to_le_bytes());
        out.extend(name.as_bytes());
        out.extend(size.to_le_bytes());
        out.extend(body);
    }

    #[test]
    fn corrupt_payload_is_rejected_before_any_entry_is_installed() {
        let mut good = Vec::new();
        entry(&mut good, "config/dict.txt", 2, b"ok");
        let mut raw = good.clone();
        raw.extend(0u32.to_le_bytes());
        let (_tmp, mut file) = test_payload(&raw, None);
        let span = payload_span(&mut file).unwrap().unwrap();
        let mut entries = 0;
        read_payload(&mut file, &span, |name, size, body| {
            assert_eq!((name, size), ("config/dict.txt", 2));
            let mut bytes = Vec::new();
            body.read_to_end(&mut bytes)?;
            assert_eq!(bytes, b"ok");
            entries += 1;
            Ok(())
        })
        .unwrap();
        assert_eq!(entries, 1);

        for (name, size) in [
            ("../escape.txt", 1),
            ("/escape.txt", 1),
            ("C:escape.txt", 1),
            (r"dir\..\escape.txt", 1),
            ("nested/NUL.txt", 1),
            ("over-budget.txt", u64::MAX),
            ("truncated.txt", 10),
        ] {
            let mut malformed = good.clone();
            entry(&mut malformed, name, size, b"x");
            malformed.extend(0u32.to_le_bytes());
            let (_tmp, mut file) = test_payload(&malformed, None);
            let span = payload_span(&mut file).unwrap().unwrap();
            assert!(
                read_payload(&mut file, &span, |_, _, _| panic!("installed {name:?}")).is_err()
            );
        }

        for len in [0, u64::MAX] {
            let (_tmp, mut file) = test_payload(&raw, Some(len));
            assert!(payload_span(&mut file).is_err());
        }
    }

    #[test]
    fn failed_replacement_and_name_collisions_preserve_existing_files() {
        let dir = std::env::temp_dir();
        let (target, mut file) = TempFile::create(&dir, "karukan-replace-target").unwrap();
        file.write_all(b"original").unwrap();
        drop(file);
        let missing = target.0.with_extension("missing");
        assert!(replace(&missing, &target.0).is_err());
        assert_eq!(fs::read(&target.0).unwrap(), b"original");

        let (staged, mut file) = TempFile::create(&dir, "karukan-replace-staged").unwrap();
        file.write_all(b"new").unwrap();
        drop(file);
        assert_eq!(
            rename_noreplace(&staged.0, &target.0).unwrap_err().kind(),
            io::ErrorKind::AlreadyExists
        );
        assert_eq!(fs::read(&target.0).unwrap(), b"original");
        replace(&staged.0, &target.0).unwrap();
        assert_eq!(fs::read(&target.0).unwrap(), b"new");
    }

    #[test]
    fn versions_order() {
        assert!(version_key("0.10.0") > version_key("0.9.1"));
        assert!(version_key("0.2.0") == version_key("0.2.0"));
    }
}
