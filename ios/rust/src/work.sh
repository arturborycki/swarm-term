# An agent's work in its git worktree: $1 says what to do. The rules are those of swarmctl's Lua
# (crates/swarmctl/src/lua/extras.rs: agent.start, changes, merge, finish), which hosts with Linux
# builds don't have. Nothing here pushes, and nothing is forced except by `discard`.
set -u
export GIT_TERMINAL_PROMPT=0 GIT_EDITOR=true GIT_OPTIONAL_LOCKS=0 LC_ALL=C
g() { git -c core.quotePath=false --no-pager "$@"; }
die() { echo "$*" >&2; exit 1; }
command -v git >/dev/null || die "git isn't installed on the host"
say=$(mktemp "${TMPDIR:-/tmp}/swarm.XXXXXX") || die "can't write to the host's temporary folder"
trap 'rm -f "$say"' EXIT
# Runs git, and ends with its last fatal or error line if it fails.
try() {
    what="git $1 $2"
    git "$@" >/dev/null 2>"$say" && return
    why=$(sed -n 's/^fatal: //p; s/^error: //p' "$say" | tail -n 1)
    die "$what: ${why:-$(cat "$say")}"
}
DIFF="--no-ext-diff --no-textconv --no-color --find-renames"

# $2 folder, $3 base or "": where the work is and what it's compared with. Without a base: what
# isn't committed.
place() {
    cd -- "$1" 2>/dev/null || die "the folder $1 is gone"
    top=$(g rev-parse --show-toplevel 2>/dev/null) || die "$1 isn't in a git repository"
    cd -- "$top" || exit 1
    from=HEAD
    if [ -n "$2" ]; then
        from=$(g merge-base "$2" HEAD 2>/dev/null) || die "the branch $2 is gone"
    elif ! g rev-parse --verify --quiet HEAD >/dev/null; then
        from=$(g hash-object -t tree /dev/null)
    fi
}
uncommitted() { g status --porcelain | wc -l | tr -d ' '; }

case "$1" in
changes)
    place "$2" "$3"
    echo "folder $top"
    echo "branch $(g branch --show-current)"
    echo "head $(g rev-parse --verify --quiet HEAD)"
    echo "uncommitted $(uncommitted)"
    if [ -n "$3" ]; then echo "commits $(g rev-list --count "$3..HEAD")"; else echo "commits 0"; fi
    # Everything since the base: committed, not committed, and new files.
    # shellcheck disable=SC2086
    g diff $DIFF --numstat --no-renames "$from" -- | awk '{ f++; a += $1; r += $2 } END { print "tracked " f+0 " " a+0 " " r+0 }'
    echo "untracked $(g ls-files --others --exclude-standard | wc -l | tr -d ' ')"
    ;;
diff)
    place "$2" "$3"
    # shellcheck disable=SC2086
    g diff $DIFF "$from" --
    # New files, up to a number that can still be read.
    g ls-files --others --exclude-standard | head -n 200 | while IFS= read -r f; do
        # shellcheck disable=SC2086
        g diff $DIFF --no-index -- /dev/null "$f"
    done
    exit 0
    ;;
repos)
    # $2…: folders of sessions. Prints each repository once, then the branch it's on.
    shift
    {
        for d in "$@"; do
            [ -d "$d" ] || continue
            # A worktree's repository is the one it belongs to.
            common=$(cd -- "$d" 2>/dev/null && cd -- "$(g rev-parse --git-common-dir 2>/dev/null)" 2>/dev/null && pwd -P) || continue
            case "$common" in */.git) echo "${common%/.git}" ;; esac
        done
        # macOS asks about these folders, on the Mac's own screen.
        for d in "$HOME"/*/.git "$HOME"/*/*/.git; do
            case "$d" in "$HOME"/Desktop/* | "$HOME"/Documents/* | "$HOME"/Downloads/* | "$HOME"/Library/* | "$HOME"/Movies/* | "$HOME"/Music/* | "$HOME"/Pictures/*) continue ;; esac
            [ -d "$d" ] && echo "${d%/.git}"
        done
    } | awk '!seen[$0]++' | head -n 60 | while IFS= read -r d; do
        printf '%s\t%s\n' "$d" "$(g -C "$d" branch --show-current 2>/dev/null)"
    done
    ;;
start)
    # $2 folder, $3 name (letters, digits, - _ .), $4 whether the name was made from the task.
    cd -- "$2" 2>/dev/null || die "there's no folder $2"
    root=$(g rev-parse --show-toplevel 2>/dev/null) || die "$2 isn't in a git repository"
    name=$3 n=1
    while g -C "$root" show-ref --verify --quiet "refs/heads/swarm/$name" || [ -e "$root-$name" ]; do
        [ "$4" = made ] || die "there's an agent's branch or folder named $name already: use another name"
        n=$((n + 1))
        name="$3-$n"
    done
    base=$(g -C "$root" branch --show-current)
    cd -- "$root" || exit 1
    try worktree add -b "swarm/$name" "$root-$name"
    printf '%s\n' "name $name" "repo $root" "worktree $root-$name" "branch swarm/$name" "base $base"
    ;;
where)
    # $2 worktree whose session doesn't say what it belongs to.
    cd -- "$2" 2>/dev/null || die "the worktree $2 is gone"
    common=$(cd -- "$(g rev-parse --git-common-dir 2>/dev/null)" 2>/dev/null && pwd -P) || die "$2 isn't in a git repository"
    case "$common" in */.git) ;; *) die "can't find the repository of $2" ;; esac
    echo "repo ${common%/.git}"
    echo "base $(g -C "${common%/.git}" branch --show-current)"
    ;;
merge)
    # $2 worktree, $3 repository, $4 branch, $5 base, $6 the commit that was reviewed.
    cd -- "$2" 2>/dev/null || die "the worktree $2 is gone"
    n=$(uncommitted)
    [ "$n" = 0 ] || die "$n file(s) not committed in $2"
    [ "$(g rev-parse --verify --quiet HEAD)" = "$6" ] || die "there are new commits since you looked: review them first"
    [ "$(g rev-parse --verify --quiet "refs/heads/$4")" = "$6" ] || die "the worktree isn't on $4"
    n=$(g rev-list --count "$5..HEAD" 2>/dev/null) || die "the branch $5 is gone"
    [ "$n" != 0 ] || die "nothing to merge"
    cd -- "$3" 2>/dev/null || die "the repository $3 is gone"
    on=$(g branch --show-current)
    [ "$on" = "$5" ] || die "$3 is on ${on:-no branch}, not $5"
    g rev-parse --verify --quiet MERGE_HEAD >/dev/null && die "$3 is in the middle of another merge"
    if ! git merge --no-edit "$4" >/dev/null 2>"$say"; then
        files=$(g diff --name-only --diff-filter=U | paste -s -d , - | sed 's/,/, /g')
        g rev-parse --verify --quiet MERGE_HEAD >/dev/null && git merge --abort
        [ -z "$files" ] || die "conflicts in $files; nothing was merged"
        why=$(sed -n 's/^fatal: //p; s/^error: //p' "$say" | tail -n 1)
        die "git merge: ${why:-$(cat "$say")}"
    fi
    echo "commits $n"
    ;;
finish | discard)
    # $2 worktree, $3 repository, $4 branch, $5 teardown command or "", $6 its PORT or "".
    cd -- "$2" 2>/dev/null || die "the worktree $2 is gone"
    if [ "$1" = finish ] && [ "$(uncommitted)" != 0 ]; then die "uncommitted changes in $2, so it's still there"; fi
    if [ -n "$5" ]; then
        (export SWARM_REPO="$3"; [ -z "$6" ] || export PORT="$6"; exec /bin/sh -c "$5") >"$say" 2>&1 </dev/null ||
            die "teardown failed, the worktree is still there: $(tail -n 3 "$say")"
    fi
    cd -- "$3" 2>/dev/null || die "the repository $3 is gone"
    if [ "$1" = finish ]; then
        try worktree remove "$2"
        # -d keeps a branch whose commits aren't merged anywhere.
        g branch -d "$4" >/dev/null 2>&1 || echo "kept"
    else
        try worktree remove --force "$2"
        [ -z "$4" ] || g branch -D "$4" >/dev/null 2>&1 || echo "kept"
    fi
    ;;
esac
