# The SSH session runs this script with the original remote command as $1 and the
# worker's topic, if any, as $2.
set -u

# The worker's job directory: $RWORKER_JOBS_DIR (set by current images), the
# shared /var/lib/rworker/jobs, or the login account's own on older workers.
# The shared one is group-readable for the rworker group (the operator).
if [[ -n "${RWORKER_JOBS_DIR:-}" ]]; then root=$RWORKER_JOBS_DIR
elif [[ -d /var/lib/rworker/jobs && -w /var/lib/rworker/jobs ]]; then root=/var/lib/rworker/jobs
else root="$HOME/.local/state/rworker/jobs"
fi
if [[ "$root" == "$HOME/.local/state/rworker/jobs" ]]; then job_umask=077; else job_umask=007; fi
job="$root/exec"
previous_umask=$(umask)
umask "$job_umask"
mkdir -p -- "$root" || exit 1
staging=$(mktemp -d "$root/.exec.XXXXXX") || exit 1
# mktemp -d ignores the umask: share the job with the group like the rest.
[[ "$job_umask" == 077 ]] || chmod 2770 "$staging" 2>/dev/null || chmod 0770 "$staging"
trap 'rm -rf -- "$staging"' EXIT

date -u +%FT%TZ > "$staging/started" || exit 1
printf '%s\n' "$$" > "$staging/pid" || exit 1
: > "$staging/log" || exit 1
topic=${2:-}
topic=${topic//[[:cntrl:]]/ }
[[ -z "$topic" ]] || printf '%s\n' "${topic:0:255}" > "$staging/topic" || exit 1
if ! mv -T -- "$staging" "$job" 2>/dev/null
then
  printf 'a job named exec already exists on this worker\n' >&2
  exit 1
fi
trap - EXIT
umask "$previous_umask"

# Keep the caller's streams separate while both tee into the same job log.
exec {out_fd}> >(tee -a -- "$job/log")
out_pid=$!
exec {err_fd}> >(tee -a -- "$job/log" >&2)
err_pid=$!
"${SHELL:-bash}" -c "$1" 1>&"$out_fd" 2>&"$err_fd"
status=$?
exec {err_fd}>&- {out_fd}>&-
wait "$err_pid" "$out_pid"
printf '%s\n' "$status" > "$job/exit"
exit "$status"

# vim: set ft=sh et ts=2 sw=2 :
