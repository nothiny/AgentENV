#!/bin/bash
# Phase 1.0 spike: per-sandbox userns + idmapped root + CRIU restore across ranges.
# Runs as root inside yzd-aenv-ct-dev. Touches only $D (under /state) and its own mounts.
set -u
export PATH=${CRIU_DIR:-/state/criu-shared}:$PATH
TS=$(date +%s)
D=/state/userns-spike.$TS
: "${D:?}"
case "$D" in /state/userns-spike.*) ;; *) echo "bad D"; exit 1;; esac
mkdir -p "$D"
LOG=$D/spike.log
exec > >(tee "$LOG") 2>&1
echo "D=$D"
MOUNTS=()
HELPERS=()

SRC=$D/rootfs-src
mkdir -p "$SRC"/{bin,proc,sys,dev,tmp,root,etc,run}
cp /usr/bin/busybox "$SRC/bin/busybox"
for a in sh sleep cat echo id stat ls mkdir; do ln -s busybox "$SRC/bin/$a"; done

result() { printf 'RESULT %-40s %s\n' "$1" "$2"; }

# mkns NAME BASE: userns (mapped 0->BASE x65536) + netns owned by it, pinned by bind mounts.
mkns() {
  local n=$1 base=$2
  unshare --user --net sleep infinity &
  local pid=$!
  HELPERS+=("$pid")
  for _ in $(seq 50); do
    [ "$(readlink /proc/$pid/ns/user)" != "$(readlink /proc/self/ns/user)" ] && break
    sleep 0.05
  done
  echo "0 $base 65536" > /proc/$pid/uid_map
  echo "0 $base 65536" > /proc/$pid/gid_map
  touch "$D/$n.userns" "$D/$n.netns"
  mount --bind /proc/$pid/ns/user "$D/$n.userns" && MOUNTS+=("$D/$n.userns")
  mount --bind /proc/$pid/ns/net "$D/$n.netns" && MOUNTS+=("$D/$n.netns")
  kill "$pid"; wait "$pid" 2>/dev/null; return 0
}

# mkroot NAME: idmapped clone of SRC via NAME's userns.
mkroot() {
  local n=$1
  mkdir -p "$D/$n.rootfs"
  if mount --bind -o X-mount.idmap="$D/$n.userns" "$SRC" "$D/$n.rootfs"; then
    MOUNTS+=("$D/$n.rootfs"); return 0
  fi
  return 1
}

devbinds() {
  [ "${DEVBINDS:-0}" = 1 ] || return 0
  for d in null zero full random urandom ${DEVTTY:-}; do
    printf ',\n   {"destination": "/dev/%s", "type": "bind", "source": "/dev/%s", "options": ["rbind","nosuid","noexec"]}' "$d" "$d"
  done
}

# bundle NAME BASE [criu-config]
bundle() {
  local n=$1 base=$2 cc=${3:-}
  mkdir -p "$D/$n"
  local ann=""
  [ -n "$cc" ] && ann=", \"annotations\": {\"org.criu.config\": \"$cc\"}"
  cat > "$D/$n/config.json" <<EOF
{
 "ociVersion": "1.0.2",
 "process": {"terminal": false, "user": {"uid": 0, "gid": 0},
   "args": ["/bin/sh", "-c", "exec </dev/null >/dev/null 2>&1; x=\$(seq 1 400000); echo hi > /root/f; i=0; while :; do i=\$((i+1)); echo \$i > /tmp/c; sleep 1; done"],
   "env": ["PATH=/bin"], "cwd": "/",
   "capabilities": {"bounding": ["CAP_CHOWN","CAP_DAC_OVERRIDE","CAP_FOWNER","CAP_SETUID","CAP_SETGID","CAP_KILL"],
                    "effective": ["CAP_CHOWN","CAP_DAC_OVERRIDE","CAP_FOWNER","CAP_SETUID","CAP_SETGID","CAP_KILL"],
                    "permitted": ["CAP_CHOWN","CAP_DAC_OVERRIDE","CAP_FOWNER","CAP_SETUID","CAP_SETGID","CAP_KILL"]},
   "noNewPrivileges": true},
 "root": {"path": "$D/$n.rootfs", "readonly": false},
 "hostname": "spike",
 "mounts": [
   {"destination": "/proc", "type": "proc", "source": "proc"},
   {"destination": "/dev", "type": "tmpfs", "source": "tmpfs", "options": ["nosuid","strictatime","mode=755","size=65536k"]},
   {"destination": "/sys", "type": "sysfs", "source": "sysfs", "options": ["nosuid","noexec","nodev","ro"]},
   {"destination": "/sys/fs/cgroup", "type": "cgroup", "source": "cgroup", "options": ["nosuid","noexec","nodev","relatime","ro"]}$(devbinds)
 ],
 "linux": {
   "cgroupsPath": "/userns-spike-$TS/$n",
   "uidMappings": [{"containerID": 0, "hostID": $base, "size": 65536}],
   "gidMappings": [{"containerID": 0, "hostID": $base, "size": 65536}],
   "namespaces": [{"type": "pid"}, {"type": "ipc"}, {"type": "uts"}, {"type": "mount"}, {"type": "cgroup"},
                  {"type": "user", "path": "$D/$n.userns"}, {"type": "network", "path": "$D/$n.netns"}]
 }$ann
}
EOF
}

RT_ROOT=$D/rt
rt() { local r=$1; shift; "$r" --root "$RT_ROOT-$r" "$@"; }

host_uid_of_init() { # RUNTIME ID
  local pid
  pid=$(rt "$1" state "$2" 2>/dev/null | jq -r .pid)
  awk '/^Uid:/{print $2}' "/proc/$pid/status" 2>/dev/null
}

counter() { cat "$SRC/tmp/c" 2>/dev/null; }

run_case() { # RUNTIME NAME BASE
  local r=$1 n=$2 base=$3
  echo "$base" > "$D/$n.base"
  mkns "$n" "$base" || { result "$r run $n" "FAIL mkns"; return 1; }
  mkroot "$n" || { result "$r idmap $n" "FAIL idmap mount"; return 1; }
  bundle "$n" "$base"
  [ "${NETNS_MODE:-path}" = new ] && sed -i 's|, {"type": "network", "path": "[^"]*"}|, {"type": "network"}|' "$D/$n/config.json"
  ( rt "$r" run --bundle "$D/$n" "$n" </dev/null 2>&1 | cat > "$D/$n.run.log" ) &
  sleep 1.5
  if [ "$(rt "$r" state "$n" 2>/dev/null | jq -r .status)" != running ]; then
    result "$r run $n" "FAIL $(tail -3 "$D/$n.run.log" | tr '\n' ' ')"; return 1
  fi
  sleep 1
  local hu; hu=$(host_uid_of_init "$r" "$n")
  local own; own=$(stat -c %u "$SRC/root/f" 2>/dev/null)
  local sys; sys=$(rt "$r" exec "$n" cat /proc/self/mountinfo 2>&1 | awk '$5=="/sys"{print $9}')
  local map; map=$(rt "$r" exec "$n" cat /proc/self/uid_map 2>&1 | tr -s ' ')
  result "$r run $n" "OK host_uid=$hu (want $base) ondisk_owner=$own (want 0) sysfs=$sys uid_map='$map'"
}

ckpt_restore() { # RUNTIME SRCNAME DSTNAME DSTBASE [share]
  local r=$1 s=$2 n=$3 base=$4 share=${5:-}
  local img=$D/$n.img work=$D/$n.work
  mkdir -p "$img" "$work"
  local before; before=$(counter)
  local spid; spid=$(rt "$r" state "$s" | jq -r .pid)
  if [ "${NETNS_MODE:-path}" = new ]; then
    if ! nsenter --net=/proc/$spid/ns/net ip link show eth0 >/dev/null 2>&1; then
      unshare --net sleep infinity & local peerpid=$!; HELPERS+=("$peerpid"); sleep 0.2
      nsenter --net=/proc/$spid/ns/net ip link add eth0 type veth peer name p0 netns /proc/$peerpid/ns/net || echo "veth add failed"
      nsenter --net=/proc/$spid/ns/net ip addr add 10.9.9.2/24 dev eth0
      nsenter --net=/proc/$spid/ns/net ip link set eth0 up
    fi
    echo "PRE $s links: $(nsenter --net=/proc/$spid/ns/net ip -o -4 addr | awk '{print $2,$4}' | tr '\n' ',')"
  fi
  rt "$r" checkpoint ${CKPT_FLAGS:-} --image-path "$img" --work-path "$work" "$s" > "$D/$n.ckpt.log" 2>&1
  sleep 0.5
  if ! grep -q "Dumping finished successfully" "$work/dump.log" 2>/dev/null; then
    result "$r ckpt $s" "FAIL $(tail -3 "$D/$n.ckpt.log" | tr '\n' ' ') :: $(grep -E 'Error' "$work/dump.log" 2>/dev/null | tail -3 | tr '\n' ' ')"; return 1
  fi
  local after_dump; after_dump=$(counter)
  sleep 1
  local cc=$D/$n.criu.conf
  printf 'tcp-close\ncgroup-root /userns-spike-%s/%s\n' "$TS" "$n" > "$cc"
  [ "${NETNS_MODE:-path}" = new ] && [ "$r" = crun ] && echo "empty-ns net" >> "$cc"
  [ "${JOINNS:-0}" = 1 ] && printf 'join-ns user:%s\n' "$D/$n.userns" >> "$cc"
  if [ "$share" = share ]; then
    printf 'share-pages\nshare-images-root %s\nshare-stamp %s\n' "$D" "$D/$n.stamp" >> "$cc"
  fi
  [ "${REMAP:-image}" = criu ] && echo "userns-base $base" >> "$cc"
  if [ "${REMAP:-image}" = image ] && [ "${USERNS_MODE:-create}" = create ] && [ "$base" != "$(cat "$D/$s.base")" ]; then
    for u in "$img"/userns-*.img; do python3 /state/userns-rewrite.py "$u" "$base"; done
  fi
  if [ "$n" != "$s" ]; then mkns "$n" "$base" && mkroot "$n" || { result "$r restore $n" "FAIL ns/root"; return 1; }; fi
  bundle "$n" "$base" "$cc"
  echo "$base" > "$D/$n.base"
  [ "${USERNS_MODE:-create}" = create ] && sed -i 's|{"type": "user", "path": "[^"]*"}|{"type": "user"}|' "$D/$n/config.json"
  if [ "${NETNS_MODE:-path}" = new ]; then
    sed -i 's|, {"type": "network", "path": "[^"]*"}|, {"type": "network"}|' "$D/$n/config.json"
  fi
  local env=()
  [ "$r" = crun ] && env=(env CRIU_CONFIG_FILE="$cc")
  ( "${env[@]}" "$r" --root "$RT_ROOT-$r" restore --image-path "$img" --work-path "$work" --bundle "$D/$n" "$n" </dev/null 2>&1 | cat > "$D/$n.restore.log" ) &
  sleep 3
  if [ "$(rt "$r" state "$n" 2>/dev/null | jq -r .status)" != running ]; then
    result "$r restore $s->$n base=$base $share" "FAIL $(tail -3 "$D/$n.restore.log" | tr '\n' ' ') :: $(grep -E 'Error' "$work/restore.log" 2>/dev/null | tail -4 | tr '\n' ' ')"; return 1
  fi
  sleep 1
  local now; now=$(counter)
  local links; links=$(nsenter --net=/proc/$(rt "$r" state "$n" | jq -r .pid)/ns/net ip -o link 2>/dev/null | awk -F': ' '{print $2}' | tr '\n' ',')
  local hu; hu=$(host_uid_of_init "$r" "$n")
  local maps=""
  if [ "$share" = share ]; then
    local pid; pid=$(rt "$r" state "$n" | jq -r .pid)
    maps=$(grep -c 'pages-' /proc/$pid/maps 2>/dev/null; for c in /proc/$pid/task/*/children; do for p in $(cat "$c"); do grep -c pages- /proc/$p/maps; done; done | tr '\n' ',')
  fi
  rt "$r" exec "$n" sh -c "echo x > /root/after-$n" 2>/dev/null
  local own; own=$(stat -c %u "$SRC/root/after-$n" 2>/dev/null)
  result "$r restore $s->$n base=$base $share" "links=$links newfile_owner=$own OK counter dump=$after_dump now=$now (continues if now>dump) host_uid=$hu (want $base) pages_maps=$maps"
}

/state/aenv-ct-root-setup.sh >/dev/null 2>&1 || true

for r in ${RUNTIMES:-runc crun}; do
  [ "$r" = crun ] && b1=$((0x10200000)) || b1=$((0x10000000))
  b2=$((b1 + 0x10000)); b3=$((b1 + 0x20000))
  rm -f "$SRC/tmp/c" "$SRC/root/f"
  run_case "$r" "$r-a" "$b1" || continue
  # same range, same names (restore into the pinned userns of a)
  ckpt_restore "$r" "$r-a" "$r-a" "$b1"
  # different range
  ckpt_restore "$r" "$r-a" "$r-b" "$b2"
  # different range with share-pages
  if [ "${DIAG:-0}" = 1 ]; then
    echo "DIAG state: $(rt "$r" state "$r-b" | jq -c '{pid,status}')"
    for cg in /sys/fs/cgroup/userns-spike-$TS/*/; do echo "DIAG cg $cg: $(cat $cg/cgroup.procs | tr '\n' ' ')"; done
    for p in $(cat /sys/fs/cgroup/userns-spike-$TS/$r-b/cgroup.procs); do echo "DIAG $p ppid=$(awk '{print $4}' /proc/$p/stat) $(tr '\0' ' ' < /proc/$p/cmdline) cg=$(cat /proc/$p/cgroup) uid=$(awk '/^Uid/{print $2}' /proc/$p/status)"; done
  fi
  ckpt_restore "$r" "$r-b" "$r-c" "$b3" share
  for n in "$r-a" "$r-b" "$r-c"; do rt "$r" delete -f "$n" >/dev/null 2>&1; done
done

echo "criu: $(command -v criu)"
echo "--- cleanup"
for h in "${HELPERS[@]}"; do kill "$h" 2>/dev/null; done
for ((i=${#MOUNTS[@]}-1; i>=0; i--)); do umount "${MOUNTS[$i]}" 2>/dev/null || umount -l "${MOUNTS[$i]}"; done
for cg in /sys/fs/cgroup/userns-spike-$TS/*; do [ -d "$cg" ] && rmdir "$cg"; done
rmdir /sys/fs/cgroup/userns-spike-$TS 2>/dev/null
echo "remaining spike mounts: $(grep -c "userns-spike.$TS" /proc/self/mountinfo)"
echo "done D=$D"
