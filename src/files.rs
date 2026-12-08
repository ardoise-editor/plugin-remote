//! What is done with the files of a machine, by its shell ([`crate::ssh`])
//! or, where there is none for the user, by SFTP ([`crate::sftp`]).

use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use crate::conn::{Conn, Job};
use crate::sftp::Sftp;
use crate::ssh::{self, Entry, Fail, Found, Known, Over};

/// Waits for what a machine does, on this thread.
fn wait<T>(work: impl std::future::Future<Output = Result<T, Fail>>) -> Result<T, Fail> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| Fail::Said(e.to_string()))?
        .block_on(work)
}

/// The files of a machine, for one job.
#[derive(Clone, Copy)]
pub struct Files<'a> {
    pub conn: &'a Conn,
    pub job: &'a Job,
}

/// Does the same with the shell or with SFTP.
macro_rules! either {
    ($self:ident, $name:ident($($arg:expr),*)) => {
        wait(async {
            if $self.shell() {
                ssh::$name($self.conn, $self.job, $($arg),*).await
            } else {
                Sftp::open($self.conn, $self.job).await?.$name($($arg),*).await
            }
        })
    };
}

impl Files<'_> {
    /// Finds out whether the machine has a shell for the user.
    pub fn look(&self) -> Result<(), Fail> {
        let shell = wait(async {
            match ssh::has_shell(self.conn, self.job).await {
                Ok(()) => Ok(true),
                Err(Fail::Stopped) => Err(Fail::Stopped),
                // What the shell said tells more than what SFTP does.
                Err(said) => match Sftp::open(self.conn, self.job).await {
                    Ok(_) => Ok(false),
                    Err(Fail::Stopped) => Err(Fail::Stopped),
                    Err(_) => Err(said),
                },
            }
        })?;
        let _ = self.conn.shell.set(shell);
        Ok(())
    }

    pub fn shell(&self) -> bool {
        *self.conn.shell.get().unwrap_or(&true)
    }

    pub fn list(&self, dir: &str) -> Result<(String, Vec<Entry>), Fail> {
        either!(self, list(dir))
    }

    pub fn read(&self, path: &str, limit: usize) -> Result<(String, Vec<u8>, Known), Fail> {
        either!(self, read(path, limit))
    }

    /// Writes the bytes, and says what the file is now.
    pub fn write(&self, path: &str, bytes: &[u8], over: &Over) -> Result<Known, Fail> {
        let date = self.store(path, &mut &bytes[..], bytes.len() as u64, over)?;
        Ok(Known {
            sum: Some(ssh::sum(bytes)),
            date,
        })
    }

    fn store(
        &self,
        path: &str,
        mut from: &mut (dyn Read + Send),
        len: u64,
        over: &Over,
    ) -> Result<Option<u64>, Fail> {
        either!(self, write(path, (&mut from, len), over))
    }

    pub fn make_folder(&self, path: &str) -> Result<(), Fail> {
        either!(self, make_folder(path))
    }

    pub fn rename(&self, from: &str, to: &str) -> Result<(), Fail> {
        either!(self, rename(from, to))
    }

    pub fn remove(&self, path: &str) -> Result<(), Fail> {
        let path = path.trim_end_matches('/');
        if path.is_empty() || path == "~" {
            return Err(Fail::Denied);
        }
        either!(self, remove(path))
    }

    pub fn find(&self, dir: &str, text: &str) -> Result<Vec<Found>, Fail> {
        either!(self, find(dir, text))
    }

    pub fn grep(&self, dir: &str, text: &str) -> Result<Vec<Found>, Fail> {
        if !self.shell() {
            return Err(Fail::NoShell);
        }
        wait(ssh::grep(self.conn, self.job, dir, text))
    }

    /// Copies a file or a folder of this computer to the folder `dir` of the
    /// machine. A folder that is there is added to; a file that is there is
    /// replaced if `replace` says so.
    pub fn send(&self, local: &Path, dir: &str, replace: bool) -> Result<(), Fail> {
        let said = |e: std::io::Error| Fail::Said(format!("{}: {e}", local.display()));
        let Some(name) = local.file_name() else {
            return Err(Fail::NotAFile);
        };
        let path = ssh::join(dir, &name.to_string_lossy());
        if local.is_dir() {
            match self.make_folder(&path) {
                Ok(()) => {}
                Err(Fail::Exists) if replace => {}
                Err(e) => return Err(e),
            }
            for entry in std::fs::read_dir(local).map_err(said)? {
                let entry = entry.map_err(said)?.path();
                // A link to a folder may lead back here.
                if !(entry.is_symlink() && entry.is_dir()) {
                    self.send(&entry, &path, replace)?;
                }
            }
            return Ok(());
        }
        let mut file = std::fs::File::open(local).map_err(said)?;
        let meta = file.metadata().map_err(said)?;
        if !meta.is_file() {
            return Ok(());
        }
        let over = if replace {
            Over::Anything
        } else {
            Over::Nothing
        };
        self.store(&path, &mut file, meta.len(), &over).map(|_| ())
    }

    /// Copies a file or a folder of the machine into the folder `into` of
    /// this computer, under a name that is free. Returns where it is.
    pub fn get(&self, path: &str, is_dir: bool, into: &Path) -> Result<PathBuf, Fail> {
        let name = path.rsplit('/').next().unwrap_or_default();
        let target = free(into, name)?;
        self.copy(path, is_dir, &target)?;
        Ok(target)
    }

    fn copy(&self, path: &str, is_dir: bool, target: &Path) -> Result<(), Fail> {
        let said = |e: std::io::Error| Fail::Said(format!("{}: {e}", target.display()));
        if is_dir {
            std::fs::create_dir(target).map_err(said)?;
            for entry in self.list(path)?.1 {
                // A link to a folder may lead back here.
                if !(entry.is_link && entry.is_dir) {
                    let inside = target.join(own_name(&entry.name)?);
                    match self.copy(&ssh::join(path, &entry.name), entry.is_dir, &inside) {
                        // A socket, a link to nothing: the rest is copied.
                        Err(Fail::NotAFile | Fail::Missing) => {}
                        other => other?,
                    }
                }
            }
            return Ok(());
        }
        // Whole under its name, or not there.
        let mut part = target.as_os_str().to_owned();
        part.push(".part");
        let part = PathBuf::from(part);
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&part)
            .map_err(said)?;
        let mut take = |chunk: &[u8]| file.write_all(chunk).map_err(said);
        let fetched = wait(async {
            if self.shell() {
                ssh::fetch(self.conn, self.job, path, &mut take).await
            } else {
                let mut sftp = Sftp::open(self.conn, self.job).await?;
                sftp.fetch(path, &mut take).await
            }
        });
        let kept = fetched.and_then(|()| std::fs::rename(&part, target).map_err(said));
        if kept.is_err() {
            let _ = std::fs::remove_file(&part);
        }
        kept
    }
}

/// A name a machine gave, if it stays in the folder it is put in.
fn own_name(name: &str) -> Result<&str, Fail> {
    let own = !name.is_empty() && name != "." && name != ".." && !name.contains(['/', '\\']);
    own.then_some(name).ok_or(Fail::NotAFile)
}

/// `name` in a folder, or `name (2)` if it is taken.
fn free(folder: &Path, name: &str) -> Result<PathBuf, Fail> {
    let name = own_name(name)?;
    let (stem, end) = match name.rfind('.') {
        Some(at) if at > 0 => name.split_at(at),
        _ => (name, ""),
    };
    let names =
        std::iter::once(name.to_string()).chain((2..1000).map(|n| format!("{stem} ({n}){end}")));
    names
        .map(|n| folder.join(n))
        .find(|p| p.symlink_metadata().is_err())
        .ok_or(Fail::Exists)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::machines::Machine;
    use std::os::unix::fs::{symlink, MetadataExt, PermissionsExt};
    use std::sync::Arc;

    /// A machine with its home, its `ssh`, and the sockets of connections.
    struct Fake {
        dir: tempfile::TempDir,
        sockets: tempfile::TempDir,
    }

    impl Fake {
        fn new() -> Fake {
            let fake = Fake {
                dir: tempfile::tempdir().unwrap(),
                sockets: tempfile::tempdir().unwrap(),
            };
            let script = fake.home("fake-ssh");
            std::fs::write(&script, include_str!("../tests/fake-ssh.sh")).unwrap();
            std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
            fake
        }

        fn home(&self, name: &str) -> PathBuf {
            self.dir.path().join(name)
        }

        fn text(&self, name: &str) -> String {
            std::fs::read_to_string(self.home(name)).unwrap()
        }

        fn connect(&self, host: &str) -> Result<Arc<Conn>, Fail> {
            // Each test its own: the variable is read when ssh is run.
            crate::conn::tests::with_program(&self.home("fake-ssh"));
            let job = Job::default();
            let conn = Conn::open(&Machine::typed(host), self.sockets.path(), &job)?;
            Files {
                conn: &conn,
                job: &job,
            }
            .look()?;
            Ok(conn)
        }
    }

    #[test]
    fn what_comes_from_a_machine_stays_in_its_folder_under_a_free_name() {
        for no in ["", ".", "..", "a/b", "..\\x"] {
            assert!(own_name(no).is_err(), "{no}");
        }
        let dir = tempfile::tempdir().unwrap();
        let take = |name: &str| {
            let path = free(dir.path(), name).unwrap();
            std::fs::write(&path, "").unwrap();
            path.file_name().unwrap().to_string_lossy().into_owned()
        };
        assert_eq!(take("a.tar"), "a.tar");
        assert_eq!(take("a.tar"), "a (2).tar");
        assert_eq!(take(".env"), ".env");
        assert_eq!(take(".env"), ".env (2)");
    }

    /// The same for a shell, and for SFTP where there is a server to try it.
    fn each_way(test: impl Fn(&Fake, Files)) {
        for host in ["talks", "files"] {
            let fake = Fake::new();
            let conn = match fake.connect(host) {
                Ok(conn) => conn,
                Err(e) if host == "files" => {
                    eprintln!("no sftp-server here: {e:?}");
                    continue;
                }
                Err(e) => panic!("{e:?}"),
            };
            let job = Job::default();
            let files = Files {
                conn: &conn,
                job: &job,
            };
            assert_eq!(files.shell(), host == "talks");
            test(&fake, files);
        }
    }

    #[test]
    fn folders_are_listed_and_files_read_whatever_the_machine_says_first() {
        each_way(|fake, files| {
            std::fs::create_dir_all(fake.home("site/sub dir")).unwrap();
            std::fs::write(fake.home("site/b.txt"), "bee\n").unwrap();
            std::fs::write(fake.home("site/.hidden"), "").unwrap();
            std::fs::write(fake.home("site/it's.txt"), "quote\n").unwrap();
            symlink("sub dir", fake.home("site/way")).unwrap();
            let site = fake.home("site");
            for path in [site.to_str().unwrap(), "~/site", "site/sub dir/.."] {
                let (resolved, entries) = files.list(path).unwrap();
                assert_eq!(
                    std::fs::canonicalize(&resolved).unwrap(),
                    std::fs::canonicalize(&site).unwrap()
                );
                let names: Vec<(&str, bool)> = entries
                    .iter()
                    .map(|e| (e.name.as_str(), e.is_dir))
                    .collect();
                let wanted = [
                    ("sub dir", true),
                    ("way", true),
                    (".hidden", false),
                    ("b.txt", false),
                    ("it's.txt", false),
                ];
                assert_eq!(names, wanted);
                assert_eq!((entries[3].size, entries[1].is_link), (Some(4), true));
            }
            // However it is named, a file has one whole path.
            let (first, bytes, known) = files.read("~/site/b.txt", 99).unwrap();
            assert_eq!(bytes, b"bee\n");
            assert_eq!(known.sum, Some(ssh::sum(b"bee\n")));
            assert!(known.date.is_some());
            for same in ["site/b.txt", "site/sub dir/../b.txt"] {
                assert_eq!(files.read(same, 99).unwrap().0, first, "{same}");
            }
            assert_eq!(files.read("site/it's.txt", 99).unwrap().1, b"quote\n");
            // What is not a file that can be read says so.
            let no = |path: &str, limit| files.read(path, limit).unwrap_err();
            assert_eq!(no("site/b.txt", 2), Fail::TooLarge);
            assert_eq!(no("site", 99), Fail::Folder);
            assert_eq!(no("site/none", 99), Fail::Missing);
            assert_eq!(no("/dev/null", 99), Fail::NotAFile);
        });
        let down = Fake::new().connect("down").map(|_| ());
        assert_eq!(down, Err(Fail::Said("no route".into())));
        let changed = Fake::new().connect("changed").map(|_| ());
        assert_eq!(changed, Err(Fail::HostChanged));
    }

    #[test]
    fn a_file_is_written_whole_or_not_at_all_and_stays_what_it_was() {
        each_way(|fake, files| {
            let real = fake.home("real.txt");
            std::fs::write(&real, "one\n").unwrap();
            std::fs::set_permissions(&real, std::fs::Permissions::from_mode(0o640)).unwrap();
            symlink("real.txt", fake.home("link.txt")).unwrap();
            let before = std::fs::metadata(&real).unwrap();
            let (_, _, known) = files.read("~/link.txt", 99).unwrap();
            let write = |text: &str, over: &Over| files.write("~/link.txt", text.as_bytes(), over);
            let newer = write("two\n", &Over::This(known)).unwrap();
            assert_eq!(fake.text("real.txt"), "two\n");
            assert_eq!(newer.sum, Some(ssh::sum(b"two\n")));
            // The link is one still, the file has its rights.
            assert!(fake.home("link.txt").is_symlink());
            let meta = std::fs::metadata(&real).unwrap();
            assert_eq!((meta.mode(), meta.uid()), (before.mode(), before.uid()));
            if files.shell() {
                assert_eq!(meta.ino(), before.ino());
            }
            // Someone changed it, in the same second: nothing is overwritten.
            std::fs::write(&real, "TWO\n").unwrap();
            let newer = Over::This(newer);
            assert_eq!(write("mine\n", &newer), Err(Fail::Changed));
            assert_eq!(fake.text("real.txt"), "TWO\n");
            // The date alone (a copy made before 1.2.1).
            let old = Over::This(Known {
                sum: None,
                date: Some(5),
            });
            assert_eq!(write("mine\n", &old), Err(Fail::Changed));
            assert_eq!(write("mine\n", &Over::Nothing), Err(Fail::Exists));
            // Deleted there: a change too. Sent anyway, it is there again.
            std::fs::remove_file(fake.home("link.txt")).unwrap();
            assert_eq!(write("mine\n", &newer), Err(Fail::Changed));
            write("mine\n", &Over::Anything).unwrap();
            assert_eq!(fake.text("link.txt"), "mine\n");
            // A folder closed to writing, with a file that is not.
            let closed = fake.home("closed");
            std::fs::create_dir(&closed).unwrap();
            std::fs::write(closed.join("f"), "old").unwrap();
            std::fs::set_permissions(&closed, std::fs::Permissions::from_mode(0o555)).unwrap();
            let sent = files.write("~/closed/f", b"mine\n", &Over::Anything);
            std::fs::set_permissions(&closed, std::fs::Permissions::from_mode(0o755)).unwrap();
            assert!(sent.is_ok(), "{sent:?}");
            assert_eq!(fake.text("closed/f"), "mine\n");
            // Nothing is left beside.
            let names = std::fs::read_dir(fake.dir.path()).unwrap().flatten();
            let left = names.filter(|f| f.file_name().to_string_lossy().contains(".txt."));
            assert_eq!(left.count(), 0);
        });
        // The line is cut on the way.
        let fake = Fake::new();
        std::fs::write(fake.home("f"), "two\n").unwrap();
        let conn = fake.connect("cuts").unwrap();
        let job = Job::default();
        let files = Files {
            conn: &conn,
            job: &job,
        };
        let cut = files.write("~/f", &vec![b'z'; 1 << 20], &Over::Anything);
        assert!(cut.is_err(), "{cut:?}");
        assert_eq!(fake.text("f"), "two\n");
    }

    #[test]
    fn files_and_folders_are_made_moved_copied_and_deleted() {
        each_way(|fake, files| {
            files.make_folder("~/new").unwrap();
            assert_eq!(files.make_folder("~/new"), Err(Fail::Exists));
            files.write("~/new/a b.txt", b"", &Over::Nothing).unwrap();
            assert_eq!(fake.text("new/a b.txt"), "");
            files.write("~/new/c", b"see", &Over::Nothing).unwrap();
            let over = files.rename("~/new/c", "~/new/a b.txt");
            assert_eq!(over, Err(Fail::Exists));
            files.rename("~/new/c", "~/new/d").unwrap();
            assert_eq!(fake.text("new/d"), "see");
            // A folder of this computer, of several parts, there and back.
            let here = tempfile::tempdir().unwrap();
            let top = here.path().join("top");
            std::fs::create_dir_all(top.join("in")).unwrap();
            let big: Vec<u8> = (0..3_000_000u32).map(|n| (n % 251) as u8).collect();
            std::fs::write(top.join("in/big"), &big).unwrap();
            std::fs::write(top.join("empty"), "").unwrap();
            files.send(&top, "~/new", false).unwrap();
            assert_eq!(std::fs::read(fake.home("new/top/in/big")).unwrap(), big);
            assert_eq!(files.send(&top, "~/new", false), Err(Fail::Exists));
            std::fs::write(top.join("empty"), "not now").unwrap();
            files.send(&top, "~/new", true).unwrap();
            assert_eq!(fake.text("new/top/empty"), "not now");
            symlink("..", fake.home("new/top/loop")).unwrap();
            let got = files.get("~/new/top", true, here.path()).unwrap();
            assert_eq!(got, here.path().join("top (2)"));
            assert_eq!(std::fs::read(got.join("in/big")).unwrap(), big);
            assert!(!got.join("loop").exists());
            // A folder goes with what it holds, a link alone.
            symlink("new", fake.home("way")).unwrap();
            files.remove("~/way").unwrap();
            assert!(fake.home("new/d").exists());
            files.remove("~/new").unwrap();
            assert!(!fake.home("new").exists());
            for no in ["/", "", "~", "~/"] {
                assert_eq!(files.remove(no), Err(Fail::Denied), "{no}");
            }
        });
    }

    #[test]
    fn names_and_texts_are_found_under_a_folder() {
        each_way(|fake, files| {
            std::fs::create_dir_all(fake.home("p/src/Deep")).unwrap();
            std::fs::create_dir_all(fake.home("p/node_modules")).unwrap();
            std::fs::write(
                fake.home("p/src/Deep/Main.rs"),
                "fn main() {\n  it's: \"x\"\n}",
            )
            .unwrap();
            std::fs::write(fake.home("p/node_modules/main.js"), "it's").unwrap();
            std::fs::write(fake.home("p/src/a[1]"), [0, b'i', b't', b'\'', b's']).unwrap();
            let names = |text: &str| -> Vec<(String, bool)> {
                let found = files.find("~/p", text).unwrap();
                found.into_iter().map(|f| (f.path, f.is_dir)).collect()
            };
            assert_eq!(names("main"), [("src/Deep/Main.rs".to_string(), false)]);
            assert_eq!(names("*.RS"), [("src/Deep/Main.rs".to_string(), false)]);
            assert_eq!(names("deep"), [("src/Deep".to_string(), true)]);
            assert_eq!(names("[1]"), [("src/a[1]".to_string(), false)]);
            let found = files.grep("~/p", "IT'S: \"");
            if !files.shell() {
                assert_eq!(found, Err(Fail::NoShell));
                return;
            }
            let found = found.unwrap();
            assert_eq!(found.len(), 1, "{found:?}");
            assert_eq!(found[0].path, "src/Deep/Main.rs");
            assert_eq!(found[0].line, Some((2, "it's: \"x\"".to_string())));
        });
    }

    #[test]
    fn what_is_not_wanted_any_more_stops() {
        let fake = Fake::new();
        crate::conn::tests::with_program(&fake.home("fake-ssh"));
        let job = Arc::new(Job::default());
        let stop = job.clone();
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(200));
            stop.stop();
        });
        let never = Conn::open(&Machine::typed("never"), fake.sockets.path(), &job);
        assert_eq!(never.map(|_| ()).unwrap_err(), Fail::Stopped);
    }
}
