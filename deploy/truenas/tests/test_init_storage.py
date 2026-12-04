"""Prüft init-storage.sh in einem Temp-Verzeichnis (nur POSIX-sh nötig)."""

import os
import shutil
import subprocess
import time
from pathlib import Path

import pytest
from conftest import TRUENAS, require_or_skip

SCRIPT = TRUENAS / "init-storage.sh"
EXPECTED = [
    "inbox", "work", "staging", "duplicates", "rejected", "trash",
    "library/_Unsortiert", *[f"library/{g}" for g in
    ("abc", "def", "ghi", "jkl", "mno", "pqrs", "tuv", "wxyz", "0-9")],
]  # fmt: skip


def run(root: Path, env_extra: dict | None = None, path: str | None = None):
    require_or_skip(shutil.which("sh") is not None, "sh fehlt")
    env = {
        "PATH": path or os.environ["PATH"],
        "VP_DATA_DIR": str(root),
        "VP_UID": str(os.getuid()),
        "VP_GID": str(os.getgid()),
        # Host-Mounts und echtes setfacl aus dem Spiel nehmen (Erkennung: "none", kein setfacl)
        "VP_MOUNTS_FILE": str(root.parent / f"{root.name}.mounts"),
        "VP_SETFACL": "vp-no-setfacl",
        **(env_extra or {}),
    }
    return subprocess.run(
        ["sh", str(SCRIPT)], env=env, capture_output=True, text=True, check=False
    )


def snapshot(root: Path):
    return sorted(
        (str(p.relative_to(root)), p.lstat().st_mode, p.lstat().st_gid)
        for p in root.rglob("*")
    )


def make_inbox(root: Path) -> None:
    """SMB-artiger Baum: Unterordner 0755, Datei 0600."""
    (root / "inbox/macdir/sub").mkdir(parents=True)
    (root / "inbox/macdir").chmod(0o755)
    (root / "inbox/macdir/sub").chmod(0o755)
    f = root / "inbox/macdir/a.mp4"
    f.write_bytes(b"data")
    f.chmod(0o600)


def fake_tool(bindir: Path, name: str, body: str) -> None:
    bindir.mkdir(exist_ok=True)
    f = bindir / name
    f.write_text("#!/bin/sh\n" + body)
    f.chmod(0o755)


def test_creates_all_directories(tmp_path):
    r = run(tmp_path)
    assert r.returncode == 0, r.stderr
    for d in EXPECTED:
        assert (tmp_path / d).is_dir(), d
        assert (tmp_path / d).stat().st_mode & 0o7777 == 0o2775, d


def test_idempotent(tmp_path):
    make_inbox(tmp_path)
    assert run(tmp_path).returncode == 0
    before = snapshot(tmp_path)
    r = run(tmp_path)
    assert r.returncode == 0
    assert snapshot(tmp_path) == before
    assert "0 Ordner, 0 Dateien" in r.stdout


def test_repairs_inbox_subdirs(tmp_path):
    make_inbox(tmp_path)
    r = run(tmp_path)
    assert r.returncode == 0, r.stderr
    for d in ("inbox/macdir", "inbox/macdir/sub"):
        st = (tmp_path / d).stat()
        assert st.st_mode & 0o2070 == 0o2070, d
        assert st.st_gid == os.getgid()
    f = tmp_path / "inbox/macdir/a.mp4"
    assert f.stat().st_mode & 0o060 == 0o060
    assert f.stat().st_mode & 0o010 == 0
    assert f.read_bytes() == b"data"
    assert "2 Ordner, 1 Dateien" in r.stdout


@pytest.mark.skipif(os.geteuid() != 0, reason="chown braucht root")
def test_repair_as_root_keeps_foreign_owner(tmp_path):
    make_inbox(tmp_path)
    for p in (tmp_path / "inbox/macdir").rglob("*"):
        os.chown(p, 1000, 1000)
    os.chown(tmp_path / "inbox/macdir", 1000, 1000)
    r = run(tmp_path, {"VP_UID": "568", "VP_GID": "568"})
    assert r.returncode == 0, r.stderr
    for d in ("inbox/macdir", "inbox/macdir/sub", "inbox/macdir/a.mp4"):
        st = (tmp_path / d).stat()
        assert (st.st_uid, st.st_gid) == (1000, 568), d
    assert (tmp_path / "inbox/macdir").stat().st_mode & 0o2070 == 0o2070


def test_repair_never_deletes_or_moves(tmp_path):
    make_inbox(tmp_path)
    (tmp_path / "inbox/empty").mkdir()
    (tmp_path / "inbox/.DS_Store").write_text("x")
    (tmp_path / "inbox/macdir/._a.mp4").write_text("y")

    def names():
        return sorted(
            (str(p.relative_to(tmp_path)), p.read_bytes() if p.is_file() else None)
            for p in tmp_path.rglob("*")
        )

    assert run(tmp_path, {"VP_INBOX_REPAIR": "off"}).returncode == 0  # Struktur anlegen
    before = names()
    assert run(tmp_path).returncode == 0
    assert names() == before


def test_repair_does_not_follow_symlinks(tmp_path):
    root = tmp_path / "root"
    root.mkdir()
    out = tmp_path / "outside"
    out.mkdir()
    (out / "f").write_text("z")
    out.chmod(0o700)
    (out / "f").chmod(0o600)
    make_inbox(root)
    (root / "inbox/ldir").symlink_to(out)
    (root / "inbox/lfile").symlink_to(out / "f")
    assert run(root).returncode == 0
    assert out.stat().st_mode & 0o7777 == 0o700
    assert (out / "f").stat().st_mode & 0o7777 == 0o600
    assert (root / "inbox/ldir").is_symlink()
    assert (root / "inbox/lfile").is_symlink()


def test_repair_only_inside_inbox(tmp_path):
    make_inbox(tmp_path)
    (tmp_path / "library").mkdir()
    (tmp_path / "library/x").mkdir()
    (tmp_path / "library/x").chmod(0o755)
    assert run(tmp_path).returncode == 0
    assert (tmp_path / "library/x").stat().st_mode & 0o7777 == 0o755


def test_repair_off(tmp_path):
    make_inbox(tmp_path)
    r = run(tmp_path, {"VP_INBOX_REPAIR": "off"})
    assert r.returncode == 0
    assert (tmp_path / "inbox/macdir").stat().st_mode & 0o7777 == 0o755
    assert "abgeschaltet" in r.stdout


def test_nfs4_skips_chmod(tmp_path):
    make_inbox(tmp_path)
    mounts = tmp_path.parent / f"{tmp_path.name}.mounts"
    mounts.write_text(
        f"tank/videos {tmp_path} zfs rw,xattr,nfs4acl 0 0\n/ / ext4 rw 0 0\n"
    )
    r = run(tmp_path)
    assert r.returncode == 0, r.stderr
    assert (tmp_path / "inbox/macdir").stat().st_mode & 0o7777 == 0o755
    assert "NFSv4" in r.stdout


def test_chmod_failure_is_not_fatal(tmp_path):
    make_inbox(tmp_path)
    real = shutil.which("chmod")
    bindir = tmp_path.parent / f"{tmp_path.name}.bin"
    fake_tool(
        bindir,
        "chmod",
        f'case "$*" in */inbox/*) echo "chmod: Operation not permitted" >&2; exit 1;; esac\n'
        f'exec {real} "$@"\n',
    )
    r = run(tmp_path, path=f"{bindir}:{os.environ['PATH']}")
    assert r.returncode == 0, r.stderr
    assert "unvollständig" in r.stderr
    assert (tmp_path / "inbox").stat().st_mode & 0o7777 == 0o2775


def test_timeout_is_not_fatal(tmp_path):
    make_inbox(tmp_path)
    real = shutil.which("find")
    bindir = tmp_path.parent / f"{tmp_path.name}.bin"
    fake_tool(
        bindir,
        "find",
        f'case "$1" in */inbox) exec sleep 5;; esac\nexec {real} "$@"\n',
    )
    t0 = time.monotonic()
    r = run(
        tmp_path,
        {"VP_INBOX_REPAIR_TIMEOUT": "1"},
        path=f"{bindir}:{os.environ['PATH']}",
    )
    assert r.returncode == 0, r.stderr
    assert time.monotonic() - t0 < 4
    assert "abgebrochen" in r.stderr


def _fake_setfacl(tmp_path: Path, body: str) -> tuple[Path, Path]:
    log = tmp_path.parent / f"{tmp_path.name}.facl.log"
    bindir = tmp_path.parent / f"{tmp_path.name}.facl"
    fake_tool(bindir, "setfacl", f'echo "$*" >> "{log}"\n{body}')
    return bindir / "setfacl", log


def test_default_acl_with_fake_setfacl(tmp_path):
    make_inbox(tmp_path)
    tool, log = _fake_setfacl(tmp_path, "exit 0\n")
    mounts = tmp_path.parent / f"{tmp_path.name}.mounts"
    mounts.write_text(f"tank/videos {tmp_path} zfs rw,posixacl 0 0\n")
    r = run(tmp_path, {"VP_SETFACL": str(tool)})
    assert r.returncode == 0, r.stderr
    gid = os.getgid()
    lines = log.read_text()
    assert f"-d -m g:{gid}:rwx {tmp_path}/inbox" in lines
    assert f"{tmp_path}/inbox/macdir" in lines
    assert "Standard-ACL" in r.stdout and "gesetzt" in r.stdout


def test_default_acl_skipped_without_setfacl(tmp_path):
    make_inbox(tmp_path)
    r = run(tmp_path)
    assert r.returncode == 0
    assert "Standard-ACL übersprungen" in r.stdout


def test_default_acl_failure_not_fatal(tmp_path):
    make_inbox(tmp_path)
    tool, _ = _fake_setfacl(tmp_path, "exit 1\n")
    r = run(tmp_path, {"VP_SETFACL": str(tool)})
    assert r.returncode == 0, r.stderr
    assert "nicht unterstützt" in r.stdout


def test_missing_root_fails(tmp_path):
    assert run(tmp_path / "nope").returncode != 0


def test_refuses_multiple_filesystems(tmp_path):
    # `stat` gemockt: library/abc meldet eine andere Geräte-ID
    bindir = tmp_path / "bin"
    bindir.mkdir()
    real = shutil.which("stat")
    fake = bindir / "stat"
    fake.write_text(
        f'#!/bin/sh\ncase "$3" in */library/abc) echo 999;; *) exec {real} "$@";; esac\n'
    )
    fake.chmod(0o755)
    root = tmp_path / "data"
    root.mkdir()
    r = run(root, path=f"{bindir}:{os.environ['PATH']}")
    assert r.returncode != 0
    assert "Dateisystem" in r.stderr


@pytest.mark.skipif(shutil.which("shellcheck") is None, reason="shellcheck fehlt")
def test_shellcheck_clean():
    assert subprocess.run(["shellcheck", str(SCRIPT)], check=False).returncode == 0
