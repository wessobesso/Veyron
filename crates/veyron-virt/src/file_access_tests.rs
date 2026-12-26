//! Real files and real access lists in a temporary folder that stands for a
//! home. No administrator is asked, and no libvirt is needed.

use super::*;
use std::os::unix::fs::PermissionsExt;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

/// An account that no computer here has.
const QEMU: u32 = 3_000_952;

pub(crate) fn account() -> Account {
    Account {
        uid: QEMU,
        gid: 952,
        groups: vec![QEMU],
        name: "libvirt-qemu".into(),
    }
}

/// A closed home folder, `home`, with a place for the record next to it.
pub(crate) struct Home {
    pub(crate) base: PathBuf,
}

impl Home {
    /// `None` where access lists do not work for other accounts, or where the temporary folder is
    /// itself closed, because then a test would have to change it.
    pub(crate) fn new() -> Option<Self> {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let base = std::env::temp_dir().canonicalize().ok()?.join(format!(
            "veyron-files-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&base).unwrap();
        mode(&base, 0o755);
        let home = Self { base };
        fs::create_dir_all(home.path("Downloads")).unwrap();
        mode(&home.path("Downloads"), 0o755);
        mode(&home.path(""), 0o700);
        let ready = way_to(&home.base).folders.iter().all(|folder| {
            let facts = fs::metadata(folder).unwrap();
            read_list(folder, facts.mode())
                .is_ok_and(|list| list.allows(&account(), facts.uid(), facts.gid(), PASS))
        });
        // In a container that knows no other accounts, none can get an entry.
        let entry = AccessList::from_mode(0o700).granting(&account(), 0, 0, PASS);
        let probe = home.base.join("probe");
        fs::create_dir(&probe).unwrap();
        let ready = ready && write_list(&probe, &entry).is_ok();
        if !ready {
            eprintln!("skipped: no access lists for other accounts here");
        }
        ready.then_some(home)
    }

    pub(crate) fn path(&self, name: &str) -> PathBuf {
        let home = self.base.join("home");
        if name.is_empty() {
            home
        } else {
            home.join(name)
        }
    }

    pub(crate) fn file(&self, name: &str) -> String {
        let path = self.path(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, "iso").unwrap();
        mode(&path, 0o644);
        path.display().to_string()
    }

    pub(crate) fn access(&self) -> FileAccess {
        FileAccess {
            folder: Some(self.base.join("state")),
            administrator: Box::new(|_| panic!("an administrator was asked")),
            ..FileAccess::default()
        }
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        let _ = fs::set_permissions(self.path(""), fs::Permissions::from_mode(0o700));
        let _ = fs::remove_dir_all(&self.base);
    }
}

fn mode(path: &Path, mode: u32) {
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
}

pub(crate) fn list(path: &Path) -> String {
    read_list(path, fs::metadata(path).unwrap().mode())
        .unwrap()
        .describe()
}

fn iso(path: &str) -> Vec<Wanted> {
    vec![Wanted::iso(path)]
}

fn refusal(access: &FileAccess, files: &[Wanted]) -> String {
    access.prepare(&account(), files).unwrap_err().to_string()
}

#[test]
fn an_iso_in_downloads_needs_only_the_way_through_the_home_folder() {
    let Some(home) = Home::new() else { return };
    let path = home.file("Downloads/Windows 11.iso");
    let access = home.access();
    let review = access.plan(&account(), &iso(&path)).review();
    assert_eq!(review.account, "libvirt-qemu");
    assert_eq!(
        review.grants,
        [format!("enter {}", home.path("").display())]
    );
    assert!(!review.administrator && review.problems.is_empty());
    // A plan changes nothing.
    assert_eq!(list(&home.path("")), "user::rwx,group::---,other::---");

    assert!(access.prepare(&account(), &iso(&path)).unwrap());
    // Passing, not listing, and nobody else.
    assert_eq!(
        list(&home.path("")),
        format!("user::rwx,user:{QEMU}:--x,group::---,mask::--x,other::---")
    );
    assert_eq!(
        list(&home.path("Downloads")),
        "user::rwx,group::r-x,other::r-x"
    );
    assert_eq!(list(Path::new(&path)), "user::rw-,group::r--,other::r--");
    // It is enough, so nothing is done again.
    assert!(!access.prepare(&account(), &iso(&path)).unwrap());

    // The way back leaves nothing.
    access.withdraw_unneeded(&iso(&path)).unwrap();
    assert!(list(&home.path("")).contains(&QEMU.to_string()));
    access.withdraw_unneeded(&[]).unwrap();
    assert_eq!(list(&home.path("")), "user::rwx,group::---,other::---");
    assert!(access.load().unwrap().grants.is_empty());
}

#[test]
fn every_closed_folder_and_a_closed_iso_are_opened_and_nothing_else() {
    let Some(home) = Home::new() else { return };
    let path = home.file("Downloads/images/windows/11.iso");
    let other = home.file("Downloads/images/private.txt");
    for closed in ["Downloads/images", "Downloads/images/windows"] {
        mode(&home.path(closed), 0o700);
    }
    mode(Path::new(&path), 0o600);
    mode(Path::new(&other), 0o600);
    let access = home.access();
    let review = access.plan(&account(), &iso(&path)).review();
    assert_eq!(review.grants.len(), 4, "{review:?}");
    assert!(review.grants[3].starts_with("read "));
    assert!(access.prepare(&account(), &iso(&path)).unwrap());
    assert_eq!(
        list(Path::new(&path)),
        format!("user::rw-,user:{QEMU}:r--,group::---,mask::r--,other::---")
    );
    assert_eq!(list(Path::new(&other)), "user::rw-,group::---,other::---");

    // A disk that libvirt gives to the account needs only the way.
    let disk = Wanted::given(&other);
    assert!(access.plan(&account(), &[disk]).grants.is_empty());
}

#[test]
fn removed_permissions_and_a_replaced_iso_are_noticed() {
    let Some(home) = Home::new() else { return };
    let path = home.file("Downloads/a.iso");
    mode(Path::new(&path), 0o600);
    let access = home.access();
    access.prepare(&account(), &iso(&path)).unwrap();

    // chmod turns the entry off without removing it.
    mode(&home.path(""), 0o700);
    assert_eq!(access.plan(&account(), &iso(&path)).grants.len(), 1);
    assert!(access.prepare(&account(), &iso(&path)).unwrap());

    // Another file at the same path.
    let new = home.file("Downloads/b.iso");
    mode(Path::new(&new), 0o600);
    fs::rename(&new, &path).unwrap();
    assert_eq!(access.plan(&account(), &iso(&path)).grants.len(), 1);
    assert!(access.prepare(&account(), &iso(&path)).unwrap());

    access.withdraw_unneeded(&[]).unwrap();
    assert_eq!(list(&home.path("")), "user::rwx,group::---,other::---");
    assert_eq!(list(Path::new(&path)), "user::rw-,group::---,other::---");

    fs::remove_file(&path).unwrap();
    assert!(refusal(&access, &iso(&path)).contains("does not exist"));
}

#[test]
fn a_replaced_iso_keeps_only_what_the_new_one_needs() {
    let Some(home) = Home::new() else { return };
    let (first, second) = (home.file("old/a.iso"), home.file("new/b.iso"));
    mode(&home.path("old"), 0o700);
    mode(&home.path("new"), 0o700);
    let access = home.access();
    access.prepare(&account(), &iso(&first)).unwrap();
    access.prepare(&account(), &iso(&second)).unwrap();
    access.withdraw_unneeded(&iso(&second)).unwrap();
    assert_eq!(list(&home.path("old")), "user::rwx,group::---,other::---");
    assert!(list(&home.path("new")).contains(&QEMU.to_string()));
    assert!(list(&home.path("")).contains(&QEMU.to_string()));
}

/// The home folder of the reference computer had an entry for another account.
#[test]
fn entries_of_others_stay_and_gain_nothing() {
    let Some(home) = Home::new() else { return };
    let path = home.file("Downloads/a.iso");
    // A mask without rights turns the entry of 1951 off.
    let original =
        AccessList::read("user::rwx,user:1951:r-x,group::r-x,mask::---,other::---").unwrap();
    write_list(&home.path(""), &original).unwrap();
    let access = home.access();
    access.prepare(&account(), &iso(&path)).unwrap();
    let facts = fs::metadata(home.path("")).unwrap();
    let now = read_list(&home.path(""), facts.mode()).unwrap();
    let other = Account {
        uid: 1951,
        gid: 952,
        groups: vec![1951],
        name: "other".into(),
    };
    for bit in [1, 2, 4] {
        assert!(
            !now.allows(&other, facts.uid(), facts.gid(), bit),
            "{now:?}"
        );
    }
    assert!(now.allows(&account(), facts.uid(), facts.gid(), PASS));
    assert!(!now.allows(&account(), facts.uid(), facts.gid(), READ));
    access.withdraw_unneeded(&[]).unwrap();
    assert_eq!(list(&home.path("")), original.describe());

    // What somebody else changed meanwhile is kept.
    access.prepare(&account(), &iso(&path)).unwrap();
    let facts = fs::metadata(home.path("")).unwrap();
    let mut changed = read_list(&home.path(""), facts.mode()).unwrap();
    changed.set(Tag::User(1952), 5);
    changed.set(Tag::Mask, 5);
    write_list(&home.path(""), &changed).unwrap();
    access.withdraw_unneeded(&[]).unwrap();
    let left = list(&home.path(""));
    assert!(left.contains("user:1952:r-x"), "{left}");
    assert!(!left.contains(&QEMU.to_string()), "{left}");
}

#[test]
fn links_are_followed_and_not_changed() {
    let Some(home) = Home::new() else { return };
    let path = home.file("real/a.iso");
    mode(&home.path("real"), 0o700);
    let link = home.path("Downloads/link.iso");
    std::os::unix::fs::symlink("../real/a.iso", &link).unwrap();
    let link = link.display().to_string();
    let access = home.access();
    assert!(access.prepare(&account(), &iso(&link)).unwrap());
    assert!(list(&home.path("real")).contains(&QEMU.to_string()));
    // Both names lead to the same file, so both need the folder.
    access.withdraw_unneeded(&iso(&path)).unwrap();
    assert!(list(&home.path("real")).contains(&QEMU.to_string()));

    let round = home.path("round");
    std::os::unix::fs::symlink("round", &round).unwrap();
    assert!(refusal(&access, &iso(&round.display().to_string())).contains("cannot be opened"));
}

#[test]
fn a_change_between_check_and_grant_is_refused() {
    let Some(home) = Home::new() else { return };
    let path = home.file("Downloads/a.iso");
    let access = home.access();
    let plan = access.plan(&account(), &iso(&path));
    let grant = &plan.grants[0];
    // The folder is replaced by a link to another one.
    fs::rename(home.path(""), home.base.join("moved")).unwrap();
    let secret = home.base.join("secret");
    fs::create_dir(&secret).unwrap();
    mode(&secret, 0o700);
    std::os::unix::fs::symlink(&secret, home.path("")).unwrap();
    assert!(change(grant, &grant.before, &grant.after).is_err());
    assert_eq!(list(&secret), "user::rwx,group::---,other::---");
}

/// The same objects, as if they belonged to root on a removable drive.
fn drive(
    home: &Home,
    asked: impl Fn(&[String]) -> Result<()> + Send + Sync + 'static,
) -> FileAccess {
    let me = fs::metadata(&home.base).unwrap().uid();
    FileAccess {
        me: me + 1,
        root: me,
        drives: vec![home.base.clone()],
        administrator: Box::new(asked),
        ..home.access()
    }
}

#[test]
fn only_a_drive_folder_of_root_is_offered_to_an_administrator() {
    let Some(home) = Home::new() else { return };
    let path = home.file("Downloads/a.iso");
    let calls = Arc::new(Mutex::new(0));
    let count = Arc::clone(&calls);
    let access = drive(&home, move |arguments| {
        *count.lock().unwrap() += 1;
        run_launcher(&mut Command::new("/usr/bin/bash"), arguments)
    });
    let review = access.plan(&account(), &iso(&path)).review();
    assert!(review.administrator, "{review:?}");
    // The real launcher, without root.
    if Path::new("/usr/bin/setfacl").exists() {
        assert!(access.prepare(&account(), &iso(&path)).unwrap());
        assert_eq!(*calls.lock().unwrap(), 1);
        assert_eq!(
            list(&home.path("")),
            format!("user::rwx,user:{QEMU}:--x,group::---,mask::--x,other::---")
        );
    }

    // Elsewhere, objects of root and of other users stay closed.
    let mut elsewhere = drive(&home, |_| panic!("an administrator was asked"));
    elsewhere.drives.clear();
    mode(&home.path(""), 0o700);
    assert!(refusal(&elsewhere, &iso(&path)).contains("belongs to another user"));
    let mut stranger = drive(&home, |_| panic!("an administrator was asked"));
    stranger.root += 7;
    assert!(refusal(&stranger, &iso(&path)).contains("belongs to another user"));
}

#[test]
fn a_declined_authorization_changes_nothing() {
    let Some(home) = Home::new() else { return };
    let path = home.file("Downloads/a.iso");
    let access = drive(&home, |_| {
        Err(Error::FileAccess("the authorization was cancelled".into()))
    });
    let error = refusal(&access, &iso(&path));
    assert!(error.contains("needs an administrator"), "{error}");
    assert!(error.contains("authorization was cancelled"), "{error}");
    assert_eq!(list(&home.path("")), "user::rwx,group::---,other::---");
    assert!(access.load().unwrap().grants.is_empty());

    // Success that is only claimed is not believed.
    let lies = drive(&home, |_| Ok(()));
    assert!(refusal(&lies, &iso(&path)).contains("still may not"));
}

#[test]
fn the_launcher_refuses_what_was_not_reviewed_and_undoes_its_own_part() {
    if !Path::new("/usr/bin/setfacl").exists() {
        return;
    }
    let Some(home) = Home::new() else { return };
    let run = |arguments: &[String]| {
        run_launcher(&mut Command::new("/usr/bin/bash"), arguments)
            .map_err(|error| error.to_string())
    };
    let entry = |path: &Path, inode_offset: u64, after: &str| {
        let facts = fs::metadata(path).unwrap();
        vec![
            "d".to_string(),
            format!(
                "{}:{}:{}",
                facts.dev(),
                facts.ino() + inode_offset,
                facts.uid()
            ),
            list(path),
            after.to_string(),
            path.display().to_string(),
        ]
    };
    let after = format!("user::rwx,user:{QEMU}:--x,group::---,mask::--x,other::---");
    let (first, second) = (home.path(""), home.path("Downloads"));
    let before = (list(&first), list(&second));
    let refused = run(&[entry(&first, 0, &after), entry(&second, 1, &after)].concat());
    assert!(refused.unwrap_err().contains("changed since"));
    assert_eq!((list(&first), list(&second)), before);
    let refused = run(&entry(&first, 0, "user::rwx;id"));
    assert!(refused.unwrap_err().contains("unexpected access list"));
    assert!(run(&[]).unwrap_err().contains("wrong arguments"));
    assert_eq!(list(&first), before.0);
}

#[test]
fn a_file_is_not_opened_if_the_record_cannot_be_written() {
    let Some(home) = Home::new() else { return };
    let path = home.file("Downloads/a.iso");
    let mut access = home.access();
    access.folder = None;
    assert!(refusal(&access, &iso(&path)).contains("record"));
    assert_eq!(list(&home.path("")), "user::rwx,group::---,other::---");
}

#[test]
fn the_rules_of_access_lists() {
    let who = |uid, groups: &[u32]| Account {
        uid,
        gid: 952,
        groups: groups.to_vec(),
        name: String::new(),
    };
    let list = AccessList::read("user::rwx,user:5:r-x,group::r--,group:7:--x,mask::r--,other::--x")
        .unwrap();
    assert_eq!(AccessList::parse(&list.bytes()).unwrap(), list);
    let may = |account: &Account, bit| list.allows(account, 1, 2, bit);
    assert!(may(&who(1, &[]), 2));
    assert!(may(&who(5, &[]), READ) && !may(&who(5, &[]), PASS));
    assert!(may(&who(9, &[2]), READ) && !may(&who(9, &[2]), PASS));
    // A member of a listed group is not one of the others.
    assert!(!may(&who(9, &[7]), PASS));
    assert!(may(&who(9, &[9]), PASS));
    assert!(may(&who(0, &[]), 7));
    assert!(AccessList::parse(&[2, 0, 0, 0, 1]).is_none());
    assert!(AccessList::parse(&[1, 0, 0, 0]).is_none());
}

#[test]
fn the_account_comes_from_libvirt() {
    let capabilities = "<capabilities><host>\
        <secmodel><model>none</model><doi>0</doi></secmodel>\
        <secmodel><model>dac</model><doi>0</doi>\
        <baselabel type='kvm'>+3000952:+3000953</baselabel>\
        <baselabel type='qemu'>+3000954:+3000954</baselabel></secmodel></host></capabilities>";
    let of = |xml| Account::of(capabilities, xml).unwrap();
    assert_eq!(of("").uid, 3_000_952);
    assert_eq!(of("").groups, [3_000_953]);
    assert_eq!(of("<domain type='qemu'></domain>").uid, 3_000_954);
    let own = "<domain type='kvm'><devices><disk><source file='/a'>\
        <seclabel model='dac'><label>+7:+7</label></seclabel></source></disk></devices>\
        <seclabel type='static' model='dac'><label>+3000960:+3000960</label></seclabel></domain>";
    assert_eq!(of(own).uid, 3_000_960);
    assert_eq!(Account::from_label("root:root").unwrap().uid, 0);
    assert!(Account::of("<capabilities/>", "").is_none());
}

#[test]
fn the_files_of_a_definition_are_found() {
    let base = std::env::temp_dir().join(format!("veyron-files-xml-{}", std::process::id()));
    fs::write(&base, "table").unwrap();
    let table = base.display().to_string();
    let xml = format!(
        "<domain type='kvm'><os>\
        <loader readonly='yes'>/usr/share/code.fd</loader><nvram>/pool/vars.fd</nvram></os><devices>\
        <disk type='file' device='disk'><source file='/pool/a.qcow2'/>\
        <backingStore type='file'><source file='/pool/base.qcow2'/></backingStore></disk>\
        <disk type='file' device='cdrom'><source file='/home/me/A &amp; B.iso'/></disk>\
        <disk type='file' device='cdrom'><source file='/home/me/c.iso' startupPolicy='optional'/></disk>\
        <disk type='file' device='cdrom'><target dev='sdb'/></disk>\
        <disk type='block' device='disk'><source dev='/dev/sda'/></disk>\
        </devices><qemu:commandline><qemu:arg value='-acpitable'/>\
        <qemu:arg value='file={table}'/><qemu:arg value='file=/missing/log'/>\
        </qemu:commandline></domain>"
    );
    let found: Vec<_> = wanted_files(&xml)
        .into_iter()
        .map(|file| (file.path.display().to_string(), file.how, file.optional))
        .collect();
    fs::remove_file(&base).unwrap();
    assert_eq!(
        found,
        [
            ("/pool/a.qcow2".to_string(), Use::Given, false),
            ("/pool/base.qcow2".into(), Use::Given, false),
            ("/home/me/A & B.iso".into(), Use::Read, false),
            ("/home/me/c.iso".into(), Use::Read, true),
            ("/usr/share/code.fd".into(), Use::Given, false),
            ("/pool/vars.fd".into(), Use::Given, true),
            (table, Use::ReadAsIs, true),
        ]
    );
}

#[test]
fn a_private_mount_is_recognized() {
    let facts = fs::metadata("/").unwrap();
    let device = format!("{}:{}", libc::major(facts.dev()), libc::minor(facts.dev()));
    let line = |kind: &str, options: &str| {
        format!("40 1 {device} / / rw shared:1 - {kind} source {options}\n")
    };
    assert!(is_private_mount(
        &facts,
        &line("fuse.sshfs", "rw,user_id=1000")
    ));
    assert!(!is_private_mount(
        &facts,
        &line("fuse.sshfs", "rw,allow_other")
    ));
    assert!(!is_private_mount(&facts, &line("fuseblk", "rw")));
    assert!(!is_private_mount(&facts, &line("btrfs", "rw")));
}
