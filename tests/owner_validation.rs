//! `process_init`'s owner validation (`OwnerValidation`): libgit2's check
//! that refuses a repository another principal owns (`GIT_EOWNER`). With
//! `Off`, such a repository opens. With `On`, it is refused, as libgit2
//! refuses it by default.
//!
//! Each case runs in a child process, as tests/oom.rs's do: this binary, run
//! again with only its `child` test, the case in `LIBRADICLE_OWNER_CASE` and
//! the repository in `LIBRADICLE_OWNER_REPO`. `process_init` changes
//! process-wide state, so it runs first in the child, on its one thread.
//!
//! The repository is a bare one, opened as heartwood's storage opens its
//! repositories (`BARE | NO_DOTGIT | NO_SEARCH`). For a bare repository,
//! libgit2 checks the owner of its directory alone, and the test hands that
//! directory to another principal:
//!
//! - **Unix:** to `nobody` (65534) when the test runs as root, and to root
//!   otherwise, through `sudo -n chown`. The test needs one or the other;
//!   CI's runners have passwordless sudo. libgit2 accepts root as an owner
//!   only through `SUDO_UID`, which the children don't get.
//! - **Windows:** to `SYSTEM` (`icacls /setowner`, which needs an elevated
//!   administrator, as CI's runner is). libgit2 accepts `SYSTEM` only for a
//!   token that is a member of it, which the administrator's isn't. That is
//!   the same refusal as an Administrators owner under a restricted token
//!   that holds Administrators deny-only.
//!
//! Each case first checks the repository opens before its owner changes, and
//! is refused after it in a child that never calls `process_init`: so a
//! refusal is the owner's, not the repository's.
//!
//! Every child opens with libgit2's search paths empty (`process_init`, or
//! `isolate_git_config` alone): libgit2's check also accepts a repository a
//! global or system `safe.directory` names, and a CI runner's system
//! configuration can name `*`, as GitHub's images do.

use std::path::{Path, PathBuf};
use std::process::Command;

use git2::{Repository, RepositoryOpenFlags};
use libradicle::OwnerValidation;

/// The child's case. Without it, `child` passes and does nothing.
const CASE: &str = "LIBRADICLE_OWNER_CASE";

/// The repository the child opens.
const REPO: &str = "LIBRADICLE_OWNER_REPO";

/// The line a child prints with its outcome.
const OUTCOME: &str = "outcome: ";

/// With owner validation off, a repository another principal owns opens.
#[test]
fn off_opens_a_repository_another_principal_owns() {
    let repo = Foreign::new("off");
    assert_eq!(run("off", &repo.path), "opened");
}

/// With it on, the same repository is refused with `GIT_EOWNER`, as libgit2
/// refuses it without `process_init` (with its search paths emptied alone).
#[test]
fn on_refuses_it_as_libgit2_does_by_default() {
    let repo = Foreign::new("on");
    assert_refused(&run("on", &repo.path));
}

/// A later call changes nothing, its `owner_validation` included; and a
/// setup that refuses (SQLite already initialized) leaves the check on.
#[test]
fn a_later_call_and_a_refused_setup_change_nothing() {
    let repo = Foreign::new("later");
    assert_eq!(run("off-then-on", &repo.path), "opened");
    assert_refused(&run("refused-setup", &repo.path));
}

#[test]
fn child() {
    let Ok(case) = std::env::var(CASE) else {
        return;
    };
    let repo = PathBuf::from(std::env::var_os(REPO).expect("the repository"));
    match case.as_str() {
        "default" => isolate(),
        "off" => init(OwnerValidation::Off),
        "on" => init(OwnerValidation::On),
        "off-then-on" => {
            init(OwnerValidation::Off);
            init(OwnerValidation::On);
        }
        "refused-setup" => {
            let db = sqlite::open(":memory:").unwrap();
            db.execute("SELECT 1").unwrap();
            // SAFETY: the one thread that uses libgit2 or SQLite in this
            // child. SQLite is initialized: the call must refuse.
            match unsafe { libradicle::process_init(OwnerValidation::Off) } {
                Err(libradicle::Error::ProcessInit(_)) => {}
                other => panic!("process_init after SQLite: {other:?}"),
            }
            // It emptied no search path either.
            isolate();
        }
        other => panic!("unknown case {other:?}"),
    }
    let outcome = match open(&repo) {
        Ok(_) => "opened".to_owned(),
        Err(e) => format!("refused: {:?}: {}", e.code(), e.message()),
    };
    println!("{OUTCOME}{outcome}");
}

fn init(owner_validation: OwnerValidation) {
    // SAFETY: first in the child, on the one thread that uses libgit2 or
    // SQLite, before either is used. A second call has no requirement.
    unsafe { libradicle::process_init(owner_validation) }.expect("process_init");
}

/// libgit2's search paths emptied, and nothing else (the module's docs).
fn isolate() {
    // SAFETY: on the one thread that uses libgit2 in this child, as its
    // contract asks.
    unsafe { libradicle::isolate_git_config() }.expect("isolate_git_config");
}

/// As heartwood's storage opens a repository: bare, by its path alone.
fn open(path: &Path) -> Result<Repository, git2::Error> {
    Repository::open_ext(
        path,
        RepositoryOpenFlags::BARE | RepositoryOpenFlags::NO_DOTGIT | RepositoryOpenFlags::NO_SEARCH,
        std::iter::empty::<&std::ffi::OsStr>(),
    )
}

/// A bare repository whose directory another principal owns (the module's
/// docs), removed on drop.
struct Foreign {
    root: PathBuf,
    path: PathBuf,
}

impl Foreign {
    fn new(name: &str) -> Foreign {
        let root = std::env::temp_dir().join(format!("lr-owner-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let path = root.join("repo.git");
        Repository::init_bare(&path).unwrap();
        let repo = Foreign { root, path };
        assert_eq!(
            run("default", &repo.path),
            "opened",
            "the test's own repository opens"
        );
        give_away(&repo.path);
        assert_refused(&run("default", &repo.path));
        repo
    }
}

impl Drop for Foreign {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

/// Makes another principal the owner of `dir`, and only of it.
#[cfg(unix)]
fn give_away(dir: &Path) {
    use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};

    let mine = std::fs::metadata(dir).unwrap().uid();
    if mine == 0 {
        std::os::unix::fs::chown(dir, Some(65534), None).unwrap();
    } else {
        // Writable by the test still, which removes what it holds on drop;
        // the directory above it is the test's own.
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o777)).unwrap();
        let status = Command::new("sudo")
            .args(["-n", "chown", "0"])
            .arg(dir)
            .status()
            .expect("sudo: the test needs root or passwordless sudo");
        assert!(
            status.success(),
            "sudo -n chown: {status}; the test needs root or passwordless sudo"
        );
    }
    assert_ne!(
        std::fs::metadata(dir).unwrap().uid(),
        mine,
        "the owner changed"
    );
}

/// Makes `SYSTEM` the owner of `dir`, and only of it.
#[cfg(windows)]
fn give_away(dir: &Path) {
    let out = Command::new("icacls")
        .arg(dir)
        .args(["/setowner", "*S-1-5-18"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "icacls /setowner: {}\nstdout:\n{}\nstderr:\n{}",
        out.status,
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

/// Runs `case` in a child against `repo`, and returns its outcome.
fn run(case: &str, repo: &Path) -> String {
    let out = Command::new(std::env::current_exe().unwrap())
        .args(["child", "--exact", "--nocapture", "--test-threads=1"])
        .env(CASE, case)
        .env(REPO, repo)
        .env_remove("SUDO_UID")
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    let what = format!(
        "case {case}: {}\nstdout:\n{stdout}\nstderr:\n{}",
        out.status,
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(out.status.success(), "{what}");
    stdout
        .lines()
        // The harness may print `test child ... ` on the same line.
        .find_map(|line| line.split_once(OUTCOME).map(|(_, outcome)| outcome))
        .unwrap_or_else(|| panic!("no outcome: {what}"))
        .to_owned()
}

fn assert_refused(outcome: &str) {
    assert!(
        outcome.starts_with("refused: Owner: ") && outcome.contains("not owned by current user"),
        "{outcome}"
    );
}
