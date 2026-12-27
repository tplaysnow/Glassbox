//! Reading other apps' settings files, and replacing them: whole or not at all.
//!
//! The new text goes to a file beside the old one, which then takes its name in one step. So nobody ever finds
//! half a file or none, and a power cut leaves either the old or the new one. Right before that the old file is
//! locked and compared with what was read: if its app wrote to it meanwhile, the change is worked out again.
//!
//! (ReplaceFile would keep the permissions without any help. But it takes two steps, and for a moment there is no
//! file: an app that starts just then thinks it has no settings, and what an app saves just then is lost.)

use std::fs::{self, File, FileTimes, Metadata, OpenOptions};
use std::io::{self, ErrorKind, Read, Write};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::{FileTimesExt, MetadataExt, OpenOptionsExt};
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::ptr::null_mut;
use std::time::Duration;

use windows_sys::Win32::Security::{GetFileSecurityW, SetFileSecurityW, DACL_SECURITY_INFORMATION, SE_DACL_AUTO_INHERITED, SE_DACL_AUTO_INHERIT_REQ};
use windows_sys::Win32::Storage::FileSystem::{
    GetFileInformationByHandle, MoveFileExW, BY_HANDLE_FILE_INFORMATION, DELETE, FILE_ATTRIBUTE_ENCRYPTED, FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_NOT_CONTENT_INDEXED,
    FILE_ATTRIBUTE_SYSTEM, FILE_SHARE_DELETE, FILE_SHARE_READ, MOVEFILE_WRITE_THROUGH,
};

use super::Fail;

/// No settings file is this big: it must be something else.
const MAX_LEN: u64 = 64 << 20;
/// The attributes a new file takes over from the one it replaces.
const KEEP: u32 = FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_SYSTEM | FILE_ATTRIBUTE_NOT_CONTENT_INDEXED | FILE_ATTRIBUTE_ENCRYPTED;

impl From<io::Error> for Fail {
    fn from(e: io::Error) -> Fail {
        match e.raw_os_error() {
            // Open in another program, or part of it locked.
            Some(32 | 33) => Fail::InUse,
            // Not allowed, or the drive is write-protected.
            Some(5 | 19) => Fail::Denied,
            Some(39 | 112) => Fail::Full,
            _ => Fail::Unreadable,
        }
    }
}

/// The same for writing.
fn unwritten(e: io::Error) -> Fail {
    match e.into() {
        Fail::Unreadable => Fail::Denied,
        e => e,
    }
}

/// The text of a file; None if there is no such file.
pub fn read(path: &Path) -> Result<Option<String>, Fail> {
    bytes(path)?.map(|b| String::from_utf8(b).map_err(|_| Fail::Unreadable)).transpose()
}

fn bytes(path: &Path) -> Result<Option<Vec<u8>>, Fail> {
    match File::open(path) {
        Ok(f) => load(f).map(Some),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

fn load(f: impl Read) -> Result<Vec<u8>, Fail> {
    let mut b = Vec::new();
    f.take(MAX_LEN + 1).read_to_end(&mut b)?;
    if b.len() as u64 > MAX_LEN { Err(Fail::Unreadable) } else { Ok(b) }
}

/// Virus scanners and the search index open files for a moment right after they were written, and so do the
/// apps themselves: what fails because of that is tried again for about a second.
pub fn patiently<T>(mut f: impl FnMut() -> Result<T, Fail>) -> Result<T, Fail> {
    for _ in 0..12 {
        match f() {
            Err(Fail::InUse | Fail::Denied) => std::thread::sleep(Duration::from_millis(80)),
            r => return r,
        }
    }
    f()
}

/// Gives the text of the file at `path` ("" if there is none) to `edit`, and puts what it returns in its place;
/// None leaves the file as it is.
pub fn change(path: &Path, mut edit: impl FnMut(&str) -> Result<Option<String>, Fail>) -> Result<(), Fail> {
    let path = &real(path)?;
    for _ in 0..3 {
        let old = patiently(|| bytes(path))?;
        let text = std::str::from_utf8(old.as_deref().unwrap_or_default()).map_err(|_| Fail::Unreadable)?;
        let Some(new) = edit(text)? else {
            return Ok(());
        };
        if patiently(|| swap(path, old.as_deref(), &new))? {
            return Ok(());
        }
    }
    Err(Fail::Restless)
}

/// Settings are sometimes only a link to a file kept somewhere else: that file is the one to change.
fn real(path: &Path) -> Result<PathBuf, Fail> {
    match fs::symlink_metadata(path) {
        Ok(m) if m.file_type().is_symlink() => fs::canonicalize(path).map_err(|_| Fail::Unreadable),
        _ => Ok(path.to_owned()),
    }
}

/// Puts `new` in the place of the file at `path`, which must still say `old` (None: must not be there). False if
/// it says something else by now.
fn swap(path: &Path, old: Option<&[u8]>, new: &str) -> Result<bool, Fail> {
    let Some(old) = old else {
        let beside = Beside::write(path, new, None)?;
        // SAFETY: two zero-terminated strings.
        if unsafe { MoveFileExW(wide(&beside.path).as_ptr(), wide(path).as_ptr(), MOVEFILE_WRITE_THROUGH) } != 0 {
            return Ok(true);
        }
        let e = io::Error::last_os_error();
        return if e.kind() == ErrorKind::AlreadyExists { Ok(false) } else { Err(unwritten(e)) };
    };

    let meta = match fs::metadata(path) {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(false),
        m => m?,
    };
    if meta.permissions().readonly() {
        return Err(Fail::ReadOnly);
    }
    let beside = Beside::write(path, new, Some(&meta))?;
    // As long as this is open nobody else can write to the file.
    let mut lock = OpenOptions::new().read(true).share_mode(FILE_SHARE_READ | FILE_SHARE_DELETE).open(path)?;
    if load(&mut lock)? != old {
        return Ok(false);
    }
    // The file under its other name, in a folder of dotfiles say, would be left behind with the old text.
    if names(&lock) > 1 {
        return Err(Fail::Shape);
    }
    let mut moved = fs::rename(&beside.path, path);
    if moved.is_err() {
        // Not every drive can do that while the file is open.
        drop(lock);
        moved = fs::rename(&beside.path, path);
    }
    match moved {
        Ok(()) => Ok(true),
        // Windows calls this "access denied", too.
        Err(_) if held(path) => Err(Fail::InUse),
        Err(e) => Err(unwritten(e)),
    }
}

/// How many names a file has (hard links).
fn names(f: &File) -> u32 {
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: an open handle, and a struct to fill in.
    if unsafe { GetFileInformationByHandle(f.as_raw_handle(), &mut info) } != 0 { info.nNumberOfLinks } else { 1 }
}

/// Is the file open in a program that doesn't let others replace it?
fn held(path: &Path) -> bool {
    OpenOptions::new().access_mode(DELETE).open(path).err().map(Fail::from) == Some(Fail::InUse)
}

/// Clears away the copy that a Glassbox may have left beside the file at `path` when it was cut off.
pub fn sweep(path: &Path) {
    let Ok(path) = real(path) else {
        return;
    };
    let left = beside(&path);
    // A new one belongs to a Glassbox that is still at it.
    let old = |m: Metadata| m.modified().is_ok_and(|t| t.elapsed().is_ok_and(|t| t > Duration::from_secs(60)));
    if fs::metadata(&left).is_ok_and(old) {
        let _ = fs::remove_file(left);
    }
}

fn beside(path: &Path) -> PathBuf {
    let mut name = path.file_name().unwrap_or_default().to_owned();
    name.push(".glassbox.tmp");
    path.with_file_name(name)
}

/// A new file beside the one it is going to replace. If nothing comes of that, it goes away again.
struct Beside {
    path: PathBuf,
}

impl Beside {
    /// `like`: about the file at `path`, if there is one. The new one gets its permissions, attributes and age.
    fn write(path: &Path, text: &str, like: Option<&Metadata>) -> Result<Beside, Fail> {
        let beside = beside(path);
        let _ = fs::remove_file(&beside);
        // It is a copy of the user's settings, keys and all. So nobody else gets to open it while it is written,
        // and nothing is written before the right people are the only ones who may.
        let attributes = like.map_or(0, |m| m.file_attributes() & KEEP);
        let file = OpenOptions::new().write(true).create_new(true).share_mode(0).attributes(attributes).open(&beside);
        let mut file = match file {
            Err(e) if e.kind() == ErrorKind::NotFound => return Err(Fail::NoFolder),
            Err(e) if e.kind() == ErrorKind::AlreadyExists => return Err(Fail::InUse), // by another Glassbox
            f => f.map_err(unwritten)?,
        };
        let beside = Beside { path: beside };
        if let Some(like) = like {
            let may = permissions(path)?;
            if may != permissions(&beside.path)? {
                permit(&beside.path, &may)?;
            }
            if let Ok(born) = like.created() {
                let _ = file.set_times(FileTimes::new().set_created(born));
            }
        }
        file.write_all(text.as_bytes()).and_then(|()| file.sync_all()).map_err(unwritten)?;
        Ok(beside)
    }
}

impl Drop for Beside {
    fn drop(&mut self) {
        let _ = patiently(|| match fs::remove_file(&self.path) {
            Err(e) if e.kind() != ErrorKind::NotFound => Err(e.into()),
            _ => Ok(()),
        });
    }
}

/// Who may do what with a file, the way Windows keeps it. Empty on a drive that knows no such thing.
fn permissions(path: &Path) -> Result<Vec<u64>, Fail> {
    let path = wide(path);
    let mut len = 0;
    // SAFETY: asks for the length only.
    unsafe { GetFileSecurityW(path.as_ptr(), DACL_SECURITY_INFORMATION, null_mut(), 0, &mut len) };
    let mut sd = vec![0u64; (len as usize).div_ceil(8)];
    // SAFETY: the buffer has (at least) `len` bytes and is aligned.
    if unsafe { GetFileSecurityW(path.as_ptr(), DACL_SECURITY_INFORMATION, sd.as_mut_ptr().cast(), len, &mut len) } != 0 {
        return Ok(sd);
    }
    match io::Error::last_os_error().raw_os_error() {
        Some(1 | 50) => Ok(Vec::new()),
        _ => Err(Fail::Denied),
    }
}

fn permit(path: &Path, sd: &[u64]) -> Result<(), Fail> {
    let mut sd = sd.to_vec();
    let Some(head) = sd.first_mut() else {
        return Ok(());
    };
    // The second half of the first four bytes are flags. That a file goes along with changes to its folder
    // (AUTO_INHERITED) is only taken over together with the request for it (AUTO_INHERIT_REQ).
    if *head >> 16 & u64::from(SE_DACL_AUTO_INHERITED) != 0 {
        *head |= u64::from(SE_DACL_AUTO_INHERIT_REQ) << 16;
    }
    // SAFETY: a zero-terminated string, and what `permissions` got from Windows.
    let ok = unsafe { SetFileSecurityW(wide(path).as_ptr(), DACL_SECURITY_INFORMATION, sd.as_mut_ptr().cast()) } != 0;
    if ok { Ok(()) } else { Err(Fail::Denied) }
}

fn wide(p: &Path) -> Vec<u16> {
    p.as_os_str().encode_wide().chain(Some(0)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mcp::connect::tests::scratch;
    use windows_sys::Win32::Storage::FileSystem::FILE_SHARE_WRITE;

    fn list(dir: &Path) -> Vec<String> {
        let mut v: Vec<String> = fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
        v.sort();
        v
    }

    fn to(new: &str) -> impl FnMut(&str) -> Result<Option<String>, Fail> {
        let new = new.to_owned();
        move |_| Ok(Some(new.clone()))
    }

    #[test]
    fn replaces_and_creates() {
        let dir = scratch("file-swap");
        let f = dir.join("sétt ings.json");
        // Not there yet.
        change(&f, |old| {
            assert_eq!(old, "");
            Ok(Some("one".into()))
        })
        .unwrap();
        assert_eq!(read(&f).unwrap().as_deref(), Some("one"));
        // There, and hidden: it stays hidden and keeps its age.
        let hide = std::process::Command::new("attrib").args(["+h"]).arg(&f).status().unwrap();
        assert!(hide.success());
        let born = fs::metadata(&f).unwrap().created().unwrap();
        change(&f, |old| Ok(Some(format!("{old} two é")))).unwrap();
        assert_eq!(read(&f).unwrap().as_deref(), Some("one two é"));
        assert_ne!(fs::metadata(&f).unwrap().file_attributes() & FILE_ATTRIBUTE_HIDDEN, 0);
        assert_eq!(fs::metadata(&f).unwrap().created().unwrap(), born);
        // Nothing to change: not even touched.
        let at = fs::metadata(&f).unwrap().modified().unwrap();
        change(&f, |_| Ok(None)).unwrap();
        assert_eq!(fs::metadata(&f).unwrap().modified().unwrap(), at);
        // An empty file is there, too.
        let empty = dir.join("empty");
        fs::write(&empty, "").unwrap();
        change(&empty, to("x")).unwrap();
        assert_eq!(read(&empty).unwrap().as_deref(), Some("x"));
        assert_eq!(list(&dir), ["empty", "sétt ings.json"]);
        assert_eq!(read(&dir.join("none")).unwrap(), None);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn keeps_who_may_read_it() {
        let dir = scratch("file-acl");
        let f = dir.join("s.json");
        let icacls = |args: &[&str]| assert!(std::process::Command::new("icacls").arg(&f).args(args).output().unwrap().status.success());
        fs::write(&f, "a").unwrap();
        let usual = permissions(&f).unwrap();
        assert!(!usual.is_empty());
        change(&f, to("b")).unwrap();
        assert!(permissions(&f).unwrap() == usual);
        // One more user (Guests), then only those who are named: neither is what the folder would give a new file.
        for args in [&["/grant", "*S-1-5-32-546:(R)"][..], &["/inheritance:d"], &["/remove", "*S-1-5-32-546"]] {
            icacls(args);
            let special = permissions(&f).unwrap();
            assert!(special != usual, "{args:?}");
            change(&f, |old| Ok(Some(format!("{old}+")))).unwrap();
            assert_eq!(permissions(&f).unwrap(), special, "{args:?}");
        }
        assert_eq!(read(&f).unwrap().as_deref(), Some("b+++"));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn starts_over_when_the_file_changes() {
        let dir = scratch("file-race");
        let f = dir.join("s.json");
        fs::write(&f, "a").unwrap();
        // Another program writes to it while the first change is worked out: the second one is based on that.
        let mut n = 0;
        change(&f, |old| {
            n += 1;
            if n == 1 {
                fs::write(&f, "b").unwrap();
            }
            Ok(Some(format!("{old}+")))
        })
        .unwrap();
        assert_eq!((n, read(&f).unwrap().as_deref()), (2, Some("b+")));
        // It doesn't stop: nothing is changed.
        let mut n = 0;
        let r = change(&f, |old| {
            n += 1;
            fs::write(&f, format!("c{n}")).unwrap();
            Ok(Some(format!("{old}+")))
        });
        assert_eq!((r, n, read(&f).unwrap().as_deref()), (Err(Fail::Restless), 3, Some("c3")));
        // It appears, or goes away, meanwhile.
        let g = dir.join("g.json");
        let mut n = 0;
        change(&g, |old| {
            n += 1;
            match n {
                1 => fs::write(&g, "new").unwrap(),
                2 => fs::remove_file(&g).unwrap(),
                _ => {}
            }
            Ok(Some(format!("{old}+")))
        })
        .unwrap();
        assert_eq!((n, read(&g).unwrap().as_deref()), (3, Some("+")));
        assert_eq!(list(&dir), ["g.json", "s.json"]);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn leaves_it_alone_when_it_cannot() {
        let dir = scratch("file-fail");
        let f = dir.join("s.json");
        let same = |what: &str| assert_eq!(fs::read(&f).unwrap(), b"a", "{what}");
        fs::write(&f, "a").unwrap();
        // The change itself says no.
        assert_eq!(change(&f, |_| Err(Fail::Shape)), Err(Fail::Shape));
        same("refused");
        // Read-only.
        let set = |on: bool| {
            let mut p = fs::metadata(&f).unwrap().permissions();
            p.set_readonly(on);
            fs::set_permissions(&f, p).unwrap();
        };
        set(true);
        assert_eq!(change(&f, to("b")), Err(Fail::ReadOnly));
        same("read-only");
        set(false);
        // Open in another program: for reading only, for writing too, and for itself alone.
        for share in [FILE_SHARE_READ, FILE_SHARE_READ | FILE_SHARE_WRITE, 0] {
            let other = OpenOptions::new().read(true).share_mode(share).open(&f).unwrap();
            assert_eq!(change(&f, to("b")), Err(Fail::InUse), "{share}");
            drop(other);
            same("in use");
        }
        let other = OpenOptions::new().append(true).open(&f).unwrap();
        assert_eq!(change(&f, to("b")), Err(Fail::InUse), "someone may be writing");
        drop(other);
        // Only for a moment: that is waited for.
        let other = OpenOptions::new().read(true).share_mode(0).open(&f).unwrap();
        let t = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(250));
            drop(other);
        });
        change(&f, to("b")).unwrap();
        t.join().unwrap();
        assert_eq!(fs::read(&f).unwrap(), b"b");
        // Not text, no folder, a folder.
        fs::write(&f, b"\xFF\xFE{\0}\0").unwrap();
        assert_eq!(change(&f, to("b")), Err(Fail::Unreadable));
        assert_eq!(change(&dir.join("no").join("s.json"), to("b")), Err(Fail::NoFolder));
        assert!(!dir.join("no").exists());
        fs::create_dir(dir.join("d.json")).unwrap();
        assert_eq!(change(&dir.join("d.json"), to("b")), Err(Fail::Denied));
        // Another name for the same file: replacing it would part them.
        fs::write(&f, "a").unwrap();
        fs::hard_link(&f, dir.join("kept.json")).unwrap();
        assert_eq!(change(&f, to("b")), Err(Fail::Shape));
        same("two names");
        fs::remove_file(dir.join("kept.json")).unwrap();
        change(&f, to("b")).unwrap();
        assert_eq!(list(&dir), ["d.json", "s.json"]);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn clears_away_what_a_crash_left() {
        let dir = scratch("file-stale");
        let f = dir.join("s.json");
        fs::write(&f, "a").unwrap();
        let left = dir.join("s.json.glassbox.tmp");
        fs::write(&left, "half of someth").unwrap();
        change(&f, to("b")).unwrap();
        assert_eq!((fs::read(&f).unwrap().as_slice(), list(&dir)), (&b"b"[..], vec!["s.json".to_owned()]));
        // Another Glassbox is at it right now: its file isn't touched.
        let other = OpenOptions::new().write(true).create_new(true).share_mode(0).open(&left).unwrap();
        assert_eq!(change(&f, to("c")), Err(Fail::InUse));
        sweep(&f);
        assert!(left.exists());
        other.set_modified(std::time::SystemTime::now() - Duration::from_secs(90)).unwrap();
        drop(other);
        assert_eq!(fs::read(&f).unwrap(), b"b");
        // It never came back for it.
        sweep(&f);
        assert_eq!(list(&dir), ["s.json"]);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn follows_links() {
        let dir = scratch("file-link");
        let (kept, home) = (dir.join("dotfiles"), dir.join("home"));
        fs::create_dir(&kept).unwrap();
        fs::write(kept.join("s.json"), "a").unwrap();
        // A folder that is a link.
        let made = std::process::Command::new("cmd").args(["/c", "mklink", "/J"]).arg(&home).arg(&kept).output().unwrap();
        assert!(made.status.success());
        change(&home.join("s.json"), to("b")).unwrap();
        assert_eq!(fs::read(kept.join("s.json")).unwrap(), b"b");
        assert_eq!(list(&kept), ["s.json"]);
        // A file that is one. Only administrators and developers may make those.
        let link = dir.join("link.json");
        if std::os::windows::fs::symlink_file(kept.join("s.json"), &link).is_err() {
            println!("links to files can't be made here: not tested");
        } else {
            change(&link, to("c")).unwrap();
            assert!(fs::symlink_metadata(&link).unwrap().file_type().is_symlink());
            assert_eq!(fs::read(kept.join("s.json")).unwrap(), b"c");
            fs::remove_file(kept.join("s.json")).unwrap();
            assert_eq!(change(&link, to("d")), Err(Fail::Unreadable));
            fs::remove_file(&link).unwrap();
        }
        let _ = fs::remove_dir(&home);
        let _ = fs::remove_dir_all(dir);
    }
}
