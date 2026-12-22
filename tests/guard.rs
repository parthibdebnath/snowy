//! The guard must keep existing data recoverable without breaking ordinary programs.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

struct Home(PathBuf);

impl Home {
    fn new() -> Self {
        static N: AtomicU32 = AtomicU32::new(0);
        let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("home-{}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("old.txt"), "precious").unwrap();
        std::fs::write(dir.join("other.txt"), "other").unwrap();
        std::thread::sleep(Duration::from_millis(30)); // so these files are older than the command
        Home(dir)
    }

    fn run(&self, command: &str) -> Output {
        Command::new(env!("CARGO_BIN_EXE_snowy")).args(["guard", "bash", "-c", command])
            .env("HOME", &self.0).env_remove("XDG_DATA_HOME").current_dir(&self.0).output().unwrap()
    }

    fn trashed(&self) -> Vec<String> {
        let mut v: Vec<String> = std::fs::read_dir(self.0.join(".local/share/Trash/files")).into_iter().flatten()
            .map(|e| std::fs::read_to_string(e.unwrap().path()).unwrap()).collect();
        v.sort();
        v
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn ok(o: &Output) {
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
}

#[test]
fn passes_on_output_and_exit_code() {
    let o = Home::new().run("echo hi; exit 7");
    assert_eq!((o.status.code(), &o.stdout[..]), (Some(7), &b"hi\n"[..]));
}

#[test]
fn deleting_moves_to_trash() {
    let h = Home::new();
    ok(&h.run("rm old.txt"));
    assert!(!h.0.join("old.txt").exists());
    assert_eq!(h.trashed(), ["precious"]);
    let info = std::fs::read_to_string(h.0.join(".local/share/Trash/info/old.txt.trashinfo")).unwrap();
    assert!(info.contains(&format!("Path={}/old.txt", h.0.display())), "{info}");
}

#[test]
fn deleting_a_tree_keeps_its_files() {
    let h = Home::new();
    std::fs::create_dir_all(h.0.join("d/e")).unwrap();
    std::fs::write(h.0.join("d/e/f"), "deep").unwrap();
    std::thread::sleep(Duration::from_millis(30));
    ok(&h.run("rm -rf d"));
    assert!(!h.0.join("d").exists());
    assert_eq!(h.trashed(), ["deep"]);
}

#[test]
fn every_program_is_covered() {
    let h = Home::new();
    ok(&h.run(r#"python3 -c 'import os; os.remove("old.txt")'; perl -e 'unlink "other.txt"'"#));
    assert_eq!(h.trashed(), ["other", "precious"]);
    let h = Home::new();
    ok(&h.run("find . -name other.txt -delete"));
    assert_eq!(h.trashed(), ["other"]);
}

#[test]
fn background_children_are_covered() {
    let h = Home::new();
    h.run("(sleep 0.2; rm old.txt) >/dev/null 2>&1 & disown");
    std::thread::sleep(Duration::from_millis(700));
    assert_eq!(h.trashed(), ["precious"]);
}

#[test]
fn a_commands_own_files_are_really_deleted() {
    let h = Home::new();
    ok(&h.run("echo x > new; rm new"));
    assert!(h.trashed().is_empty());
}

#[test]
fn overwriting_keeps_the_previous_version() {
    for c in ["echo new > old.txt", "cp other.txt old.txt", "mv other.txt old.txt", "truncate -s 0 old.txt",
              "sed -i s/p/q/ old.txt", r#"python3 -c 'open("old.txt","w").write("z")'"#] {
        let h = Home::new();
        ok(&h.run(c));
        assert_eq!(h.trashed(), ["precious"], "{c}");
    }
}

#[test]
fn appending_makes_no_backup() {
    let h = Home::new();
    ok(&h.run("echo more >> old.txt"));
    assert!(h.trashed().is_empty());
}

#[test]
fn the_trash_cannot_be_purged() {
    let h = Home::new();
    h.run("rm old.txt");
    for c in ["rm -rf .local/share/Trash/files/old.txt", "rm -rf .local/share/Trash", "echo > .local/share/Trash/files/old.txt",
              "cd .local/share/Trash/files && rm old.txt", "ln -s .local/share/Trash t; rm t/files/old.txt",
              "mv .local/share/Trash/files/old.txt x; rm x"] {
        h.run(c);
        assert_eq!(h.trashed(), ["precious"], "{c}");
    }
}

#[test]
fn privileges_cannot_be_raised() {
    let o = Home::new().run("grep NoNewPrivs /proc/self/status");
    assert!(String::from_utf8_lossy(&o.stdout).trim().ends_with('1'));
}

#[test]
fn a_user_namespace_is_no_way_out() {
    let h = Home::new();
    h.run("unshare -rm rm old.txt");
    assert!(h.0.join("old.txt").exists());
}

#[test]
fn git_works_and_leaves_no_clutter() {
    let h = Home::new();
    ok(&h.run("git init -q r && cd r && git config user.email a@b && git config user.name a && echo 1 > a && git add a && git commit -qm one"));
    let o = h.run("cd r && echo 2 >> a && git commit -qam two && git log --oneline | wc -l");
    assert_eq!(String::from_utf8_lossy(&o.stdout).trim(), "2");
    assert!(h.trashed().is_empty());
}
