//! Diagnosis of permission errors (`EPERM`/`EACCES`) during inbox ingest (#418).
//!
//! A failed `rename`/`create_dir_all` is turned into a [`PermissionDenied`] that names the
//! operation, both paths, owner/mode/ACL kind of the involved folders, the service's own ids
//! and a hint for the operator. Everything except the fact gathering is pure and testable.

use std::fmt;
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

/// Which filesystem operation was denied.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FsOp {
    MoveToWork,
    MoveToRejected,
    CreateWorkDir,
    WriteMarker,
}

impl FsOp {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::MoveToWork => "rename_to_work",
            Self::MoveToRejected => "rename_to_rejected",
            Self::CreateWorkDir => "create_dir",
            Self::WriteMarker => "write_marker",
        }
    }
}

/// Kind of ACL found on a path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AclKind {
    None,
    Posix,
    Nfs4,
    Unknown,
}

impl AclKind {
    fn as_str(self) -> &'static str {
        match self {
            Self::None => "keine",
            Self::Posix => "POSIX",
            Self::Nfs4 => "NFSv4",
            Self::Unknown => "unbekannt",
        }
    }
}

/// Owner, mode and ACL kind of a path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FsFacts {
    pub uid: u32,
    pub gid: u32,
    /// Full `st_mode` (type bits included); use [`FsFacts::perm_bits`] for display.
    pub mode: u32,
    pub acl: AclKind,
}

impl FsFacts {
    pub fn perm_bits(&self) -> u32 {
        self.mode & 0o7777
    }

    /// Facts for `path` (not following symlinks); `None` if it cannot be inspected.
    pub fn of(path: &Path) -> Option<FsFacts> {
        let md = std::fs::symlink_metadata(path).ok()?;
        Some(FsFacts {
            uid: md.uid(),
            gid: md.gid(),
            mode: md.mode(),
            acl: acl_kind(path),
        })
    }
}

fn acl_kind(path: &Path) -> AclKind {
    use rustix::io::Errno;
    let mut found_none = true;
    for (name, kind) in [
        ("system.nfs4_acl_xdr", AclKind::Nfs4),
        ("system.nfs4_acl", AclKind::Nfs4),
        ("system.posix_acl_access", AclKind::Posix),
    ] {
        match rustix::fs::getxattr(path, name, &mut [0u8; 0][..]) {
            Ok(_) => return kind,
            // ERANGE: the attribute exists but does not fit the empty buffer.
            Err(Errno::RANGE) => return kind,
            Err(Errno::NODATA) => {}
            Err(_) => found_none = false,
        }
    }
    if found_none {
        AclKind::None
    } else {
        AclKind::Unknown
    }
}

/// Effective ids of this process.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessIds {
    pub uid: u32,
    pub gid: u32,
    pub groups: Vec<u32>,
}

impl ProcessIds {
    pub fn current() -> Self {
        let groups = std::fs::read_to_string("/proc/self/status")
            .ok()
            .map(|s| parse_groups(&s))
            .unwrap_or_default();
        Self {
            uid: rustix::process::geteuid().as_raw(),
            gid: rustix::process::getegid().as_raw(),
            groups,
        }
    }

    fn in_group(&self, gid: u32) -> bool {
        self.gid == gid || self.groups.contains(&gid)
    }
}

fn parse_groups(status: &str) -> Vec<u32> {
    status
        .lines()
        .find_map(|l| l.strip_prefix("Groups:"))
        .map(|rest| {
            rest.split_whitespace()
                .filter_map(|g| g.parse().ok())
                .collect()
        })
        .unwrap_or_default()
}

/// A denied operation with everything needed to explain it.
#[derive(Debug)]
pub struct PermissionDenied {
    pub op: FsOp,
    pub from: PathBuf,
    pub to: Option<PathBuf>,
    pub errno: Option<i32>,
    pub source: io::Error,
    pub file: Option<FsFacts>,
    pub parent: Option<(PathBuf, FsFacts)>,
    pub target_parent: Option<(PathBuf, FsFacts)>,
    pub process: ProcessIds,
    pub hint: String,
}

/// `EPERM` or `EACCES` (OpenZFS reports a missing delete right as `EPERM`).
pub fn is_permission_error(e: &io::Error) -> bool {
    e.kind() == io::ErrorKind::PermissionDenied || matches!(e.raw_os_error(), Some(1 | 13))
}

/// Builds the diagnosis; `facts` supplies owner/mode per path (injectable for tests).
pub fn diagnose(
    op: FsOp,
    from: &Path,
    to: Option<&Path>,
    source: io::Error,
    process: ProcessIds,
    facts: impl Fn(&Path) -> Option<FsFacts>,
) -> PermissionDenied {
    let with_facts = |p: Option<&Path>| {
        let p = p?;
        facts(p).map(|f| (p.to_owned(), f))
    };
    let file = facts(from);
    let parent = with_facts(from.parent());
    let target_parent = with_facts(to.and_then(Path::parent));
    let errno = source.raw_os_error();
    let hint = hint(
        file.as_ref(),
        parent.as_ref(),
        target_parent.as_ref(),
        &process,
    );
    PermissionDenied {
        op,
        from: from.to_owned(),
        to: to.map(Path::to_owned),
        errno,
        source,
        file,
        parent,
        target_parent,
        process,
        hint,
    }
}

/// Write and search permission on a directory according to its mode bits.
fn can_write_dir(f: &FsFacts, p: &ProcessIds) -> bool {
    if p.uid == 0 {
        return true;
    }
    let bits = f.perm_bits();
    let triple = if f.uid == p.uid {
        (bits >> 6) & 7
    } else if p.in_group(f.gid) {
        (bits >> 3) & 7
    } else {
        bits & 7
    };
    triple & 0o3 == 0o3
}

fn hint(
    file: Option<&FsFacts>,
    parent: Option<&(PathBuf, FsFacts)>,
    target_parent: Option<&(PathBuf, FsFacts)>,
    p: &ProcessIds,
) -> String {
    if let Some((dir, f)) = parent {
        if f.perm_bits() & 0o1000 != 0 && f.uid != p.uid && file.is_none_or(|x| x.uid != p.uid) {
            return format!(
                "Sticky-Bit an {}: nur der Besitzer (uid {}) darf Dateien verschieben; `chmod -t` auf dem Ordner",
                dir.display(),
                f.uid
            );
        }
        if !can_write_dir(f, p) {
            return format!(
                "Ordner {} gehört uid {} gid {}, Modus {:04o}: der Dienst (uid {}) darf darin nichts verschieben; Gruppe des Dienstes Schreibrecht geben (`chmod -R g+rwX`) und SMB-Freigabe so einstellen, dass neue Ordner gruppenbeschreibbar sind (deploy/truenas/README.md, Inbox-Rechte)",
                dir.display(),
                f.uid,
                f.gid,
                f.perm_bits(),
                p.uid
            );
        }
    }
    if let Some((dir, f)) = target_parent
        && !can_write_dir(f, p)
    {
        return format!(
            "Zielordner {} ist für den Dienst (uid {}) nicht beschreibbar (Modus {:04o}): `storage-init` erneut laufen lassen",
            dir.display(),
            p.uid,
            f.perm_bits()
        );
    }
    let acl = [parent.map(|x| x.1.acl), target_parent.map(|x| x.1.acl)]
        .into_iter()
        .flatten()
        .find(|a| matches!(a, AclKind::Nfs4 | AclKind::Posix));
    if let Some(acl) = acl {
        return format!(
            "Modusbits erlauben das Verschieben, vermutlich verweigert die {}-ACL das Löschen (delete_child) für den Dienst; TrueNAS: Datasets, videos, Edit ACL, Gruppe apps mit Modify und Vererbung",
            acl.as_str()
        );
    }
    "Modus und Besitz erlauben es: unveränderliches Attribut (`lsattr`, `chattr -i`), macOS-`uchg` (`chflags nouchg`) oder Rechteabbildung des Mounts prüfen".to_owned()
}

impl PermissionDenied {
    /// Key for log throttling: one line per operation, folder and errno.
    pub fn throttle_key(&self) -> String {
        let dir = self.parent.as_ref().map_or_else(
            || self.from.display().to_string(),
            |p| p.0.display().to_string(),
        );
        format!(
            "{}|{}|{}",
            self.op.as_str(),
            dir,
            self.errno.unwrap_or_default()
        )
    }

    /// Folder the operation failed in (source parent), if known.
    pub fn folder(&self) -> String {
        self.parent.as_ref().map_or_else(
            || self.from.display().to_string(),
            |p| p.0.display().to_string(),
        )
    }
}

fn facts_text(f: Option<&FsFacts>) -> String {
    f.map_or_else(
        || "unbekannt".to_owned(),
        |f| format!("uid {} gid {} Modus {:04o}", f.uid, f.gid, f.perm_bits()),
    )
}

impl fmt::Display for PermissionDenied {
    fn fmt(&self, w: &mut fmt::Formatter<'_>) -> fmt::Result {
        let errno = match self.errno {
            Some(1) => "EPERM",
            Some(13) => "EACCES",
            _ => "Zugriff verweigert",
        };
        write!(w, "{}: {}", self.op.as_str(), self.from.display())?;
        if let Some(to) = &self.to {
            write!(w, " → {}", to.display())?;
        }
        write!(w, " verweigert ({errno}: {})", self.source)?;
        write!(w, "; Datei {}", facts_text(self.file.as_ref()))?;
        match &self.parent {
            Some((dir, f)) => write!(
                w,
                "; Ordner {} {} ACL {}",
                dir.display(),
                facts_text(Some(f)),
                f.acl.as_str()
            )?,
            None => write!(w, "; Ordner unbekannt")?,
        }
        write!(
            w,
            "; Dienst uid {} gid {} Gruppen {:?}; Hinweis: {}",
            self.process.uid, self.process.gid, self.process.groups, self.hint
        )
    }
}

impl std::error::Error for PermissionDenied {}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(uid: u32, gid: u32, mode: u32, acl: AclKind) -> FsFacts {
        FsFacts {
            uid,
            gid,
            mode: 0o040000 | mode,
            acl,
        }
    }

    fn svc() -> ProcessIds {
        ProcessIds {
            uid: 568,
            gid: 568,
            groups: vec![],
        }
    }

    fn run(
        src_dir: FsFacts,
        file_uid: u32,
        dst_dir: FsFacts,
        process: ProcessIds,
    ) -> PermissionDenied {
        let facts = move |p: &Path| match p.to_str().unwrap() {
            "/data/inbox/mac" => Some(src_dir),
            "/data/inbox/mac/a.mp4" => Some(FsFacts {
                uid: file_uid,
                gid: 20,
                mode: 0o100644,
                acl: AclKind::None,
            }),
            "/data/work/01" => Some(dst_dir),
            _ => None,
        };
        diagnose(
            FsOp::MoveToWork,
            Path::new("/data/inbox/mac/a.mp4"),
            Some(Path::new("/data/work/01/a.mp4")),
            io::Error::from_raw_os_error(1),
            process,
            facts,
        )
    }

    #[test]
    fn hint_sticky_dir_foreign_owner() {
        let d = run(
            dir(1000, 568, 0o3775, AclKind::None),
            1000,
            dir(568, 568, 0o2775, AclKind::None),
            svc(),
        );
        assert!(d.hint.contains("Sticky-Bit") && d.hint.contains("chmod -t"));
    }

    #[test]
    fn hint_dir_not_group_writable() {
        let d = run(
            dir(1000, 568, 0o2755, AclKind::None),
            1000,
            dir(568, 568, 0o2775, AclKind::None),
            svc(),
        );
        assert!(
            d.hint.contains("darf darin nichts verschieben"),
            "{}",
            d.hint
        );
        assert!(d.hint.contains("uid 1000") && d.hint.contains("2755"));
    }

    #[test]
    fn hint_supplementary_group_counts() {
        let mut p = svc();
        p.groups = vec![1001];
        let d = run(
            dir(1000, 1001, 0o775, AclKind::Nfs4),
            1000,
            dir(568, 568, 0o2775, AclKind::None),
            p,
        );
        assert!(d.hint.contains("NFSv4-ACL"), "{}", d.hint);
    }

    #[test]
    fn hint_target_not_writable() {
        let d = run(
            dir(1000, 568, 0o2775, AclKind::None),
            1000,
            dir(0, 0, 0o755, AclKind::None),
            svc(),
        );
        assert!(d.hint.contains("storage-init"), "{}", d.hint);
    }

    #[test]
    fn hint_fallback_immutable() {
        let d = run(
            dir(1000, 568, 0o2775, AclKind::None),
            1000,
            dir(568, 568, 0o2775, AclKind::None),
            svc(),
        );
        assert!(d.hint.contains("chattr -i"), "{}", d.hint);
    }

    #[test]
    fn display_contains_everything() {
        let d = run(
            dir(1000, 568, 0o2755, AclKind::None),
            1000,
            dir(568, 568, 0o2775, AclKind::None),
            svc(),
        );
        let t = d.to_string();
        for needle in [
            "rename_to_work",
            "/data/inbox/mac/a.mp4",
            "/data/work/01/a.mp4",
            "EPERM",
            "uid 1000",
            "Modus 2755",
            "Dienst uid 568",
            "Hinweis:",
        ] {
            assert!(t.contains(needle), "{needle} missing in {t}");
        }
        let none = diagnose(
            FsOp::CreateWorkDir,
            Path::new("/x"),
            None,
            io::Error::from_raw_os_error(13),
            svc(),
            |_| None,
        );
        assert!(none.to_string().contains("unbekannt"));
        assert!(none.to_string().contains("EACCES"));
    }

    #[test]
    fn permission_error_classification() {
        assert!(is_permission_error(&io::Error::from_raw_os_error(1)));
        assert!(is_permission_error(&io::Error::from_raw_os_error(13)));
        assert!(is_permission_error(&io::Error::from(
            io::ErrorKind::PermissionDenied
        )));
        assert!(!is_permission_error(&io::Error::from_raw_os_error(2)));
        assert!(!is_permission_error(&io::Error::from_raw_os_error(18)));
    }

    #[test]
    fn parses_supplementary_groups() {
        assert_eq!(
            parse_groups("Name:\tx\nGroups:\t568 1001 \nUmask: 0022"),
            [568, 1001]
        );
        assert!(parse_groups("Name:\tx\n").is_empty());
    }

    #[test]
    fn facts_of_reads_mode_and_owner() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let f = tmp.path().join("f");
        std::fs::write(&f, b"x").unwrap();
        std::fs::set_permissions(&f, std::fs::Permissions::from_mode(0o640)).unwrap();
        let facts = FsFacts::of(&f).unwrap();
        assert_eq!(facts.perm_bits(), 0o640);
        assert_eq!(facts.uid, std::fs::metadata(&f).unwrap().uid());
        assert!(FsFacts::of(&tmp.path().join("missing")).is_none());
    }
}
