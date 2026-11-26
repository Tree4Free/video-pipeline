#!/bin/sh
# Legt die Ordnerstruktur aus Design-Doc 3.2 an (idempotent).
# Umgebung: VP_DATA_DIR (Default /data), VP_UID/VP_GID (Default 568).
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
echo "init-storage: ok ($root)"
