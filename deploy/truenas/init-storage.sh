#!/bin/sh
# Legt die Ordnerstruktur aus Design-Doc 3.2 an (idempotent).
# Umgebung: VP_DATA_DIR (Default /data), VP_UID/VP_GID (Default 568).
# Inbox-Reparatur (nur unter $VP_DATA_DIR/inbox, nie fatal, nie löschend):
#   VP_INBOX_REPAIR          auto (Default) | off
#   VP_INBOX_REPAIR_TIMEOUT  Sekunden für die gesamte Reparatur (Default 120)
#   VP_MOUNTS_FILE, VP_SETFACL  nur für Tests (Default /proc/self/mounts, setfacl)
set -eu

root="${VP_DATA_DIR:-/data}"
uid="${VP_UID:-568}"
gid="${VP_GID:-568}"

[ -d "$root" ] || { echo "init-storage: $root existiert nicht" >&2; exit 1; }

dirs="inbox work staging duplicates rejected trash library library/_Unsortiert"
for g in abc def ghi jkl mno pqrs tuv wxyz 0-9; do
  dirs="$dirs library/$g"
done

for d in $dirs; do
  mkdir -p "$root/$d"
done

# Rename-Atomarität: alle Ordner müssen auf demselben Dateisystem liegen.
ref=$(stat -c %d "$root")
for d in $dirs; do
  dev=$(stat -c %d "$root/$d")
  if [ "$dev" != "$ref" ]; then
    echo "init-storage: $root/$d liegt auf einem anderen Dateisystem als $root (atomares rename unmöglich)" >&2
    exit 1
  fi
done

# setgid, damit per SMB geschriebene Dateien die Gruppe behalten
chown "$uid:$gid" "$root"
chmod 2775 "$root"
for d in $dirs; do
  chown "$uid:$gid" "$root/$d"
  chmod 2775 "$root/$d"
done

log() { echo "init-storage: $*"; }
warn() { echo "init-storage: $*" >&2; }

# ACL-Typ des Dateisystems unter $root aus den Mount-Optionen (längster passender Mountpunkt).
acl=unknown acl_mnt="" acl_fs=""
detect_acl_type() {
  mounts="${VP_MOUNTS_FILE:-/proc/self/mounts}"
  [ -r "$mounts" ] || return 0
  acl=none
  best=-1
  while read -r _dev mnt fstype opts _rest; do
    case "$root/" in
      "${mnt%/}/"*) ;;
      *) continue ;;
    esac
    [ "${#mnt}" -gt "$best" ] || continue
    best=${#mnt} acl_mnt=$mnt acl_fs=$fstype
    case ",$opts," in
      *,nfs4acl,*) acl=nfs4 ;;
      *,posixacl,* | *,acl,*) acl=posix ;;
      *) acl=none ;;
    esac
  done <"$mounts"
}

# Ein find-Durchlauf (Typ $1, Mindestrechte $2, chmod-Modus $3) unter Zeitbudget; setzt $count.
# Ändert nur Gruppe und Modus bereits vorhandener Einträge; folgt keinen Symlinks (-type, chgrp -h).
repair_pass() {
  ptype=$1 pperm=$2 pmode=$3
  tmp=$(mktemp)
  rc=0
  left=$((deadline - $(date +%s)))
  [ "$left" -ge 1 ] || left=1
  if [ "$acl" = nfs4 ]; then
    timeout "$left" find "$inbox" -xdev -mindepth 1 -type "$ptype" \
      \( ! -group "$gid" -o ! -perm "$pperm" \) -print \
      -exec chgrp -h "$gid" {} + >"$tmp" || rc=$?
  else
    timeout "$left" find "$inbox" -xdev -mindepth 1 -type "$ptype" \
      \( ! -group "$gid" -o ! -perm "$pperm" \) -print \
      -exec chgrp -h "$gid" {} + -exec chmod "$pmode" {} + >"$tmp" || rc=$?
  fi
  count=$(wc -l <"$tmp")
  rm -f "$tmp"
  case "$rc" in
    0) ;;
    124 | 143) warn "inbox: Reparatur nach ${timeout_s}s abgebrochen, Rest beim nächsten Start (VP_INBOX_REPAIR_TIMEOUT)"; return 1 ;;
    *) warn "inbox: Reparatur unvollständig (${count} Einträge betroffen, Rechte/ACL prüfen, README Abschnitt 3)"; return 1 ;;
  esac
}

repair_inbox() {
  deadline=$(($(date +%s) + timeout_s))
  dcount=0 fcount=0
  repair_pass d -2070 g+rwx,g+s || return 0
  dcount=$count
  repair_pass f -060 g+rw || return 0
  fcount=$count
  log "inbox: ${dcount} Ordner, ${fcount} Dateien auf Gruppe ${gid} mit Gruppenschreibrecht gesetzt"
}

default_acl_inbox() {
  if [ "$acl" = nfs4 ]; then
    log "inbox: Standard-ACL übersprungen (NFSv4-ACL-Dataset, ACL über TrueNAS-UI)"
    return 0
  fi
  if ! command -v "$setfacl" >/dev/null 2>&1; then
    log "inbox: Standard-ACL übersprungen ($setfacl nicht im Image); auf dem Host: setfacl -R -d -m g:$gid:rwx <dataset>/inbox"
    return 0
  fi
  if "$setfacl" -d -m "g:$gid:rwx" "$inbox" 2>/dev/null &&
    timeout "$timeout_s" find "$inbox" -xdev -mindepth 1 -type d -exec "$setfacl" -d -m "g:$gid:rwx" {} + 2>/dev/null; then
    log "inbox: Standard-ACL g:$gid:rwx gesetzt"
  else
    log "inbox: Standard-ACL nicht unterstützt (acltype?), übersprungen"
  fi
}

inbox="$root/inbox"
setfacl="${VP_SETFACL:-setfacl}"
timeout_s="${VP_INBOX_REPAIR_TIMEOUT:-120}"
if [ "${VP_INBOX_REPAIR:-auto}" = off ]; then
  log "inbox: Reparatur abgeschaltet (VP_INBOX_REPAIR=off)"
else
  detect_acl_type
  log "inbox: ACL-Typ $acl (Mount ${acl_mnt:-?}, ${acl_fs:-?})"
  if [ "$acl" = nfs4 ]; then
    log "inbox: NFSv4-ACL – Modusbits nicht geändert; Gruppe apps 'Modify' mit Vererbung über die TrueNAS-ACL setzen (README Abschnitt 3)"
  fi
  repair_inbox
  default_acl_inbox
fi
echo "init-storage: ok ($root)"
