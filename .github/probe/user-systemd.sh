#!/usr/bin/env bash
# #1237 段0：GitHub のランナーで、利用者の systemd と cgroup v2 が使えるか。どの項目も、だめでも次へ進む。
set -u
say() { printf '\n== %s\n' "$*"; }
root=/sys/fs/cgroup
of() { systemctl --user show -p ControlGroup --value "$1"; }
state() { systemctl --user show -p ActiveState,SubState,Result "$1" | tr '\n' ' '; }

say "環境"
uname -r; systemctl --version | head -1; stat -fc %T $root; id
echo "XDG_RUNTIME_DIR=${XDG_RUNTIME_DIR-なし} DBUS=${DBUS_SESSION_BUS_ADDRESS-なし}"
cat /proc/self/cgroup; loginctl show-user "$(id -un)" -p Linger -p State 2>&1

say "1. そのままで systemd-run --user が動くか"
if systemd-run --user --wait --quiet --collect true; then echo "OK：準備なし"; else
  echo "だめ：準備してからやり直す"
  sudo loginctl enable-linger "$(id -un)"; sudo systemctl start "user@$(id -u).service"
  export XDG_RUNTIME_DIR="/run/user/$(id -u)"; export DBUS_SESSION_BUS_ADDRESS="unix:path=$XDG_RUNTIME_DIR/bus"
  systemd-run --user --wait --quiet --collect true && echo "OK：linger と XDG_RUNTIME_DIR が要る" || { echo "だめ：使えない"; exit 1; }
fi
me=$(of basic.target); base=$root$(systemctl --user show -p ControlGroup --value -- -.slice)
echo "controllers: $(cat "$base/cgroup.controllers" 2>&1)"

say "2. 起こした側のユニットを止めても、別のユニットの子が残るか"
systemd-run --user --quiet --collect --unit=probe-svc.service -p KillMode=mixed -p Type=exec -- \
  bash -c 'systemd-run --user --quiet --collect --unit=probe-run.service --slice=probe-runs.slice -p Type=exec -p Delegate=yes -p KillMode=control-group -p TimeoutStopSec=5 -- sleep 300; exec sleep 300'
sleep 2; echo "止める前: $(state probe-run.service)"; systemctl --user stop probe-svc.service; sleep 1
echo "止めた後: svc=$(state probe-svc.service) run=$(state probe-run.service)"; cg=$(of probe-run.service); echo "cgroup: $cg"

say "3. 別のプロセスからの cgroup.kill（下の cgroup だけ／ユニットごと）"
systemd-run --user --quiet --collect --unit=probe-nest.service -p Type=exec -p Delegate=yes -- bash -c '
  c=/sys/fs/cgroup$(cut -d: -f3 /proc/self/cgroup); mkdir "$c/exec"
  bash -c "echo \$\$ > $c/exec/cgroup.procs; sleep 301 & setsid sleep 302 & exec sleep 303" & exec sleep 300'
sleep 1; n=$root$(of probe-nest.service); echo "下の前: $(grep populated "$n/exec/cgroup.events") 数=$(wc -l < "$n/exec/cgroup.procs")"
echo 1 > "$n/exec/cgroup.kill"; sleep 0.3; echo "下の後: $(grep populated "$n/exec/cgroup.events") 外側=$(state probe-nest.service)"
systemctl --user stop probe-nest.service; echo 1 > "$root$cg/cgroup.kill"; sleep 0.5; echo "ユニットごと: run=$(state probe-run.service)"

say "4. systemd-run にかかる時間（Type=exec、20回、ミリ秒）"
for i in $(seq 20); do a=$(date +%s%N); systemd-run --user --quiet --collect --unit=probe-t$i.service --slice=probe-runs.slice -p Type=exec -p Delegate=yes -- sleep 60; b=$(date +%s%N); echo $(((b-a)/1000000)); done | sort -n | paste -sd' '
for i in $(seq 20); do systemctl --user stop --no-block probe-t$i.service; done

say "5. メモリ不足で1つ殺されたとき、どこまで巻き込まれるか"
eat='import time
b=[]
while True: b.append(bytearray(8<<20)); time.sleep(0.02)'
for policy in stop continue; do
  systemd-run --user --quiet --unit=probe-oom-$policy.service -p Type=exec -p Delegate=yes -p OOMPolicy=$policy -p MemoryMax=128M -p MemorySwapMax=0 -- bash -c '
    c=/sys/fs/cgroup$(cut -d: -f3 /proc/self/cgroup); mkdir "$c/exec"
    bash -c "echo \$\$ > $c/exec/cgroup.procs; sleep 301 & python3 -c \"\$1\"; sleep 303" x "$1" & exec sleep 300' x "$eat"
  sleep 6; d=$root$(of probe-oom-$policy.service)
  echo "OOMPolicy=$policy: $(state probe-oom-$policy.service) 下に残った数=$(cat "$d/exec/cgroup.procs" 2>/dev/null | wc -l) $(grep -h oom_kill "$d/memory.events" 2>/dev/null | paste -sd' ')"
  systemctl --user stop probe-oom-$policy.service; systemctl --user reset-failed probe-oom-$policy.service 2>/dev/null
done
echo "既定の OOMPolicy: $(systemctl --user show -p DefaultOOMPolicy --value)"

say "後片付け"
sleep 1; systemctl --user list-units --all 'probe-*' --no-legend
exit 0
