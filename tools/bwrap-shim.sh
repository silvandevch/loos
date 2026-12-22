#!/bin/bash
# bwrap stand-in for the LoOS Linux layer.
#
# The LoOS kernel has per-process mount namespaces, but bubblewrap's full setup
# (user/PID namespaces, overlay of runtime+app, seccomp) is not complete yet.  This
# shim speaks bubblewrap's command-line protocol, so Flatpak's launcher works:
#
#   * reads the argument vector bubblewrap receives through `--args FD`
#     (Flatpak always passes its setup this way, NUL-separated),
#   * resolves `--ro-bind-fd FD /usr` and `--ro-bind-fd FD /app` to the real
#     runtime and application directories,
#   * applies `--setenv`, `--unsetenv`, `--clearenv` and `--chdir`,
#   * answers the `--info-fd` / `--sync-fd` handshake Flatpak waits on,
#   * execs the app with a PATH/LD_LIBRARY_PATH that points at the app (/app) and
#     runtime (/usr) instead of performing the bind mounts.
#
# Consequence, stated plainly: the app runs *without a sandbox*.  Mount, user,
# PID and network isolation are not performed here.  When the kernel primitives
# are complete, `bwrap` itself replaces this shim; until then this is the same
# non-sandboxed contract the Snap path already documents.

set -u

# --- the argument vector ------------------------------------------------------
# Flatpak spawns:  bwrap --args FD -- /usr/bin/xdg-dbus-proxy --args=FD2
# for the D-Bus proxy, then
#                  bwrap --args FD
# for the application itself (the full vector lives in the fd).
# Flatpak has two shapes:
#   bwrap --args FD -- xdg-dbus-proxy --args=FD2      (options in FD, command after --)
#   bwrap --args FD -- hello                          (options in FD, command after --)
# Older bwrap callers put everything on the command line instead.
fd_arg=""
outer_cmd=()
if [ "${1:-}" = "--args" ]; then
    fd_arg=$2
    shift 2
    if [ "${1:-}" = "--" ]; then shift; fi
    outer_cmd=("$@")
    av=()
    if [ -n "$fd_arg" ]; then
        mapfile -d '' -t av <&"$fd_arg" || true
    fi
else
    av=("$@")
fi

# The D-Bus proxy.  LoOS has no session bus yet; Flatpak tolerates the proxy
# exiting, so leave quietly instead of hanging.
if [ ${#outer_cmd[@]} -gt 0 ] && [ "${outer_cmd[0]}" = /usr/bin/xdg-dbus-proxy ]; then
    exit 0
fi

# --- flatten the options ------------------------------------------------------
declare -A envs=()
app=""          # deployment files bound at /app
rt=""           # runtime files bound at /usr
chdir=""
info_fd=""
sync_fd=""
cmd=()

i=0
n=${#av[@]}
while [ $i -lt $n ]; do
    t=${av[i]}
    case $t in
        --) i=$((i+1)); break ;;
        --*) ;;
        *) break ;;                       # first positional: the command
    esac

    case $t in
        # three-word options: OPT SRC DEST
        --ro-bind|--bind|--dev-bind|--ro-bind-try|--bind-try|--dev-bind-try)
            [ "${av[i+2]:-}" = /usr ] && rt=${av[i+1]}
            [ "${av[i+2]:-}" = /app ] && app=${av[i+1]}
            i=$((i+3)) ;;
        --ro-bind-fd|--bind-fd|--dev-bind-fd)
            dest=${av[i+2]:-}
            if [ "$dest" = /usr ] || [ "$dest" = /app ]; then
                # Resolve the inherited fd to a path. If `readlink` is absent, the fd path
                # itself works: bubblewrap fds stay open across the exec.
                src=$(readlink -f "/proc/self/fd/${av[i+1]}" 2>/dev/null) || src="/proc/self/fd/${av[i+1]}"
                [ "$dest" = /usr ] && rt=$src
                [ "$dest" = /app ] && app=$src
            fi
            i=$((i+3)) ;;
        --ro-bind-data|--bind-data)
            i=$((i+3)) ;;
        --symlink)
            i=$((i+3)) ;;
        --file)
            i=$((i+3)) ;;
        --setenv)
            envs[${av[i+1]}]=${av[i+2]:-}
            i=$((i+3)) ;;
        --unsetenv)
            unset "envs[${av[i+1]}]" 2>/dev/null || true
            i=$((i+2)) ;;
        --chdir|--tmpfs|--dir|--proc|--dev|--mqueue|--perms|--size|--lock-file|--remount-ro|--hostname|--uid|--gid|--argv0|--chmod|--cap-add|--cap-drop|--seccomp|--add-seccomp-fd|--block-fd|--userns-block-fd|--exec-label|--file-label|--json-status-fd)
            [ "$t" = --chdir ] && chdir=${av[i+1]}
            i=$((i+2)) ;;
        --info-fd)
            info_fd=${av[i+1]}; i=$((i+2)) ;;
        --sync-fd)
            sync_fd=${av[i+1]}; i=$((i+2)) ;;
        --clearenv|--unshare-user|--unshare-user-try|--unshare-pid|--unshare-ipc|--unshare-net|--unshare-uts|--unshare-cgroup|--unshare-all|--disable-userns|--assert-userns-disabled|--die-with-parent|--new-session|--as-pid-1)
            i=$((i+1)) ;;
        *)
            i=$((i+1)) ;;
    esac
done
cmd=()
if [ ${#outer_cmd[@]} -gt 0 ]; then
    cmd=("${outer_cmd[@]}")
elif [ $i -lt $n ]; then
    cmd=("${av[@]:$i}")
fi
if [ -n "${BW_SHIM_DEBUG:-}" ]; then
    echo "bwrap-shim: rt=[$rt] app=[$app] cmd=[${cmd[*]}] chdir=[$chdir]" >&2
    echo "bwrap-shim: PATH=[${envs[PATH]:-}]" >&2
fi

# --- the handshake ------------------------------------------------------------
# Flatpak reads bwrapinfo.json for "child-pid" and waits on the sync fd before
# it considers the sandbox up.
if [ -n "$info_fd" ]; then
    printf '{"child-pid": %d}\n' "$$" >&"$info_fd" 2>/dev/null || true
fi
if [ -n "$sync_fd" ]; then
    printf '\0' >&"$sync_fd" 2>/dev/null || true
fi

# --- resolve the command and libraries ---------------------------------------
# `app`/`rt` are the directories Flatpak would have mounted at /app and /usr.
[ -n "$app" ] || app=""
[ -n "$rt" ] || rt=""

find_cmd() {
    local c=$1
    if [[ $c == /* ]]; then
        # Rewrite /app/... and /usr/... into the deployment directories.
        if [ -n "$app" ] && [[ $c == /app/* ]]; then printf '%s/%s\n' "$app" "${c#/app/}"; return; fi
        if [ -n "$rt" ] && [[ $c == /usr/* ]]; then printf '%s/%s\n' "$rt" "${c#/usr/}"; return; fi
        printf '%s\n' "$c"; return
    fi
    local d
    for d in "$app/bin" "$rt/usr/bin" /usr/bin /bin; do
        [ -n "$d" ] && [ -x "$d/$c" ] && { printf '%s\n' "$d/$c"; return; }
    done
    printf '%s\n' "$c"
}

rewrite_path() {   # rewrite a PATH/LD_LIBRARY_PATH-like list
    local list=$1 out="" p
    local IFS=:
    for p in $list; do
        case $p in
            /app/*) p="$app/${p#/app/}" ;;
            /app)   p="$app" ;;
            /usr/*) [ -n "$rt" ] && p="$rt/${p#/usr/}" ;;
        esac
        out=${out:+$out:}$p
    done
    printf '%s\n' "$out"
}

# Apply the environment Flatpak asked for, then fix PATH and the library path.
for k in "${!envs[@]}"; do
    export "$k=${envs[$k]}"
done

# A real runtime brings its own C library, which only works with its own loader: bind the runtime over
# /usr and the app at /app for this process (loos-bind), where the app expects them.
ld=ld-linux-x86-64.so.2
if command -v loos-bind >/dev/null 2>&1 && [ -n "$rt" ] && { [ -e "$rt/lib/x86_64-linux-gnu/$ld" ] || [ -e "$rt/lib64/$ld" ]; }; then
    bind=("$rt:/usr")
    for d in bin lib lib64; do [ -d "$rt/$d" ] && bind+=("$rt/$d:/$d"); done
    [ -n "$app" ] && bind+=("$app:/app")
    exe=${cmd[0]:?bwrap-shim: empty command}
    if [[ $exe != /* ]]; then
        if [ -x "$app/bin/$exe" ]; then exe=/app/bin/$exe; else exe=/usr/bin/$exe; fi
    fi
    [ -n "${envs[PATH]+x}" ] || export PATH=/app/bin:/usr/bin
    export LD_LIBRARY_PATH="/app/lib${envs[LD_LIBRARY_PATH]:+:${envs[LD_LIBRARY_PATH]}}"
    cd "${chdir:-/}" 2>/dev/null || cd /
    exec loos-bind "${bind[@]}" -- "$exe" "${cmd[@]:1}"
fi

if [ -n "${envs[PATH]+x}" ]; then
    export PATH="$(rewrite_path "${envs[PATH]}")"
elif [ -n "$app" ]; then
    export PATH="$app/bin:${rt:+$rt/usr/bin:}/usr/bin"
fi

libs=""
for d in "$app/lib" "$app/lib64" "$app/lib/x86_64-linux-gnu" \
         "$rt/usr/lib" "$rt/usr/lib64" "$rt/usr/lib/x86_64-linux-gnu"; do
    [ -n "$d" ] && [ -d "$d" ] && libs=${libs:+$libs:}$d
done
[ -n "${envs[LD_LIBRARY_PATH]+x}" ] && libs=${libs:+$libs:}$(rewrite_path "${envs[LD_LIBRARY_PATH]}")
[ -n "$libs" ] && export LD_LIBRARY_PATH="$libs"

[ -n "$chdir" ] && { cd "$chdir" 2>/dev/null || cd /; } || cd / 2>/dev/null || true

if [ ${#cmd[@]} -eq 0 ]; then
    echo "bwrap-shim: empty command" >&2
    exit 1
fi

exe=$(find_cmd "${cmd[0]}")
exec "$exe" "${cmd[@]:1}"
