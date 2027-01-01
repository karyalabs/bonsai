#!/bin/bash
# Temporary: what starting Xcode's Git directly changes. Removed after.
set -uo pipefail
real=$(/usr/bin/xcrun --find git)
echo "MEASURE path $(command -v git) real $real $(git --version) cpus $(sysctl -n hw.ncpu) $(uptime | sed 's/.*load/load/')"
echo "MEASURE select $(xcode-select -p) DEVELOPER_DIR=${DEVELOPER_DIR-unset} SDKROOT=${SDKROOT-unset}"
for g in /usr/bin/git "$real"; do
  env -i HOME="$HOME" PATH=/usr/bin:/bin:/usr/sbin:/sbin "$g" -c alias.e='!env' e | sort > "$RUNNER_TEMP/env-$(basename "$(dirname "$g")")-$([[ $g == /usr/bin/git ]] && echo shim || echo real)"
  echo "MEASURE $g exec $("$g" --exec-path) system $("$g" config --system --list --show-origin 2>&1 | head -3 | tr '\n' ';')"
done
diff "$RUNNER_TEMP"/env-*-shim "$RUNNER_TEMP"/env-*-real | sed 's/^/MEASURE env /'
python3 - "$real" <<'PY'
import subprocess,sys,time
def t(a):
    r=[]
    for _ in range(40):
        s=time.time();subprocess.run(a,capture_output=True);r.append((time.time()-s)*1e3)
    r.sort();return r[20],r[38]
for _ in range(2):
    for a in (["/usr/bin/git","--version"],[sys.argv[1],"--version"],["/usr/bin/xcrun","--find","git"],["/usr/bin/xcode-select","-p"]):
        print("MEASURE start p50 %.1f p95 %.1f ms"%t(a),a)
PY
cargo test -p bonsai --test git_start --locked --no-run --features bonsai/runtime_shaders || exit 1
for _ in 1 2; do
  GITS="/usr/bin/git,$real" cargo test -p bonsai --test git_start --locked --features bonsai/runtime_shaders -- --ignored --nocapture | grep -E 'MEASURE|panicked|result'
  echo "MEASURE $(uptime | sed 's/.*load/load/')"
done
exit 1
