#!/usr/bin/env bash
# make-test-tree.sh - builds the same test tree as make-test-tree.ps1 on macOS and Linux
# (performance, memory and edge-case tests for Folder Lookup), or removes one.
#
# Usage:
#   ./make-test-tree.sh --root /tmp/TestTree --file-count 2000
#   ./make-test-tree.sh --root /tmp/TestTree --file-count 1000000
#   ./make-test-tree.sh --root /tmp/TestTree --cleanup
#
# Options:
#   --root PATH               folder to create (must not exist or must be empty; required)
#   --file-count N            files in bulk/ (default 2000)
#   --files-per-folder N      files per bulk folder (default 200)
#   --many-count N            empty files in edge/many, ONE folder (default 100000)
#   --cluster-size N          bytes per allocation unit for the allocated-size estimate
#                             (default: from the file system, else 4096)
#   --cleanup                 restore permissions, remove links, delete the tree
#                             (only a folder holding an expected.json written by this script)
#
# Notes:
#   - Writes only below --root, which must be outside the repository.
#   - Works with the bash 3.2 that ships with macOS (no associative arrays).
#   - Same layout as the PowerShell script, with "/" in keys of expected.json:
#       bulk/            --file-count files (0 to 49 KB), nested folders, no links of any kind
#       edge/unicode     accented, CJK and symbol names (plus one invalid UTF-8 name where the file
#                        system allows it: Linux ext4/xfs yes, macOS APFS no)
#       edge/longname    one name of 255 bytes (the limit on both systems)
#       edge/longpath    a path over 300 characters
#       edge/loop        symlink loop: loop/a/back -> loop
#       edge/symlinks    one directory symlink and one file symlink
#       edge/hardlink    two names for one 16 KB file (same device and inode)
#       edge/empty       empty folder
#       edge/many        --many-count empty files in one folder
#       edge/noaccess    folder with mode 000 (not enforced when running as root)
#       FakeWindows/, FakeOneDrive/   plain folders for the skip-rule tests
#   - expected.json has the same fields as on Windows: counts, per top-level folder and per folder, in
#     logical bytes and estimated allocated bytes. See its "notes" array.
#   - Files are real data (not sparse), so allocated size is close to the estimate.

set -eu

ROOT=""
FILE_COUNT=2000
FILES_PER_FOLDER=200
MANY_COUNT=100000
CLUSTER_SIZE=0
CLEANUP=0

die() { echo "error: $*" >&2; exit 1; }

while [ $# -gt 0 ]; do
    case "$1" in
        --root) ROOT="${2:-}"; shift 2 ;;
        --file-count) FILE_COUNT="${2:-}"; shift 2 ;;
        --files-per-folder) FILES_PER_FOLDER="${2:-}"; shift 2 ;;
        --many-count) MANY_COUNT="${2:-}"; shift 2 ;;
        --cluster-size) CLUSTER_SIZE="${2:-}"; shift 2 ;;
        --cleanup) CLEANUP=1; shift ;;
        -h|--help) sed -n '2,40p' "$0"; exit 0 ;;
        *) die "unknown option: $1" ;;
    esac
done

[ -n "$ROOT" ] || die "--root is required"
for v in "$FILE_COUNT" "$FILES_PER_FOLDER" "$MANY_COUNT" "$CLUSTER_SIZE"; do
    case "$v" in ''|*[!0-9]*) die "numeric options must be whole numbers" ;; esac
done

# --- safety checks ------------------------------------------------------------
SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd -P)"
REPO="$(cd "$SCRIPT_DIR/../.." && pwd -P)"
case "$ROOT" in /*) ;; *) ROOT="$(pwd -P)/$ROOT" ;; esac
ROOT="${ROOT%/}"
# resolve the parent so ".." and symlinks cannot hide a path inside the repository
PARENT="$(dirname "$ROOT")"
[ -d "$PARENT" ] || die "parent folder does not exist: $PARENT"
ROOT="$(cd "$PARENT" && pwd -P)/$(basename "$ROOT")"
case "$ROOT/" in "$REPO"/*) die "root must be outside the repository ($REPO)" ;; esac
[ "$ROOT" != "/" ] && [ "$(dirname "$ROOT")" != "/" ] || die "root must not be / or a top-level folder"

# --- cleanup mode -----------------------------------------------------------------
if [ "$CLEANUP" -eq 1 ]; then
    [ -f "$ROOT/expected.json" ] || die "no expected.json in $ROOT; refusing to delete a folder this script did not make"
    grep -q '"generator": "make-test-tree"' "$ROOT/expected.json" || die "expected.json was not written by a make-test-tree script; refusing"
    [ -d "$ROOT/edge/noaccess" ] && chmod 755 "$ROOT/edge/noaccess"
    # remove links first so nothing is followed
    [ -L "$ROOT/edge/loop/a/back" ] && rm -f "$ROOT/edge/loop/a/back"
    [ -L "$ROOT/edge/symlinks/dirlink" ] && rm -f "$ROOT/edge/symlinks/dirlink"
    [ -L "$ROOT/edge/symlinks/filelink" ] && rm -f "$ROOT/edge/symlinks/filelink"
    rm -rf "$ROOT"
    echo "Removed $ROOT"
    exit 0
fi

if [ -e "$ROOT" ] && [ -n "$(ls -A "$ROOT" 2>/dev/null)" ]; then die "root exists and is not empty: $ROOT"; fi
[ "$FILE_COUNT" -ge 1 ] && [ "$FILES_PER_FOLDER" -ge 1 ] && [ "$MANY_COUNT" -ge 1 ] || die "counts must be at least 1"

mkdir -p "$ROOT"

# --- cluster size ---------------------------------------------------------------
CLUSTER_SOURCE="parameter"
if [ "$CLUSTER_SIZE" -le 0 ]; then
    CLUSTER_SIZE="$( (stat -f -c %S "$ROOT" 2>/dev/null || stat -f %k "$ROOT" 2>/dev/null || true) | head -n 1)"
    CLUSTER_SOURCE="file system"
    case "$CLUSTER_SIZE" in ''|*[!0-9]*|0) CLUSTER_SIZE=4096; CLUSTER_SOURCE="default 4096" ;; esac
fi

# --- bookkeeping ---------------------------------------------------------------
# Statistics live in variables named S_<field>_<key with non-alphanumerics as _> (bash 3.2 has no
# associative arrays). KEYS lists the keys in creation order.
KEYS=""
keyvar() { printf '%s' "${1//[^A-Za-z0-9]/_}"; }
stat_touch() {
    local kv; kv="$(keyvar "$1")"
    case " $KEYS " in *" $1 "*) ;; *) KEYS="$KEYS $1"
        printf -v "S_folders_$kv" 0; printf -v "S_files_$kv" 0; printf -v "S_bytes_$kv" 0
        printf -v "S_alloc_$kv" 0; printf -v "S_links_$kv" 0; printf -v "S_extra_$kv" 0 ;;
    esac
}
stat_add() { # key field amount
    stat_touch "$1"
    local name="S_$2_$(keyvar "$1")" cur
    cur="${!name}"
    printf -v "$name" '%d' $((cur + $3))
}
stat_get() { local name="S_$2_$(keyvar "$1")"; printf '%s' "${!name:-0}"; }

alloc_of() { # size -> rounded up to the cluster size, 0 stays 0
    if [ "$1" -le 0 ]; then printf 0; else printf '%d' $(( ( ($1 + CLUSTER_SIZE - 1) / CLUSTER_SIZE ) * CLUSTER_SIZE )); fi
}

# 64 KB of data, sliced with bash builtins so writing a file needs no extra process
BLOB="$(head -c 65536 /dev/zero | tr '\0' 'x')"

mk_dir() { # path key  (creates missing parents, counts each new folder under key)
    local p="$1" n=0
    while [ ! -d "$p" ]; do n=$((n + 1)); p="${p%/*}"; done
    mkdir -p "$1"
    stat_add "$2" folders "$n"
}
mk_file() { # path size key
    if [ "$2" -gt 0 ]; then printf '%s' "${BLOB:0:$2}" > "$1"; else : > "$1"; fi
    stat_add "$3" files 1
    stat_add "$3" bytes "$2"
    stat_add "$3" alloc "$(alloc_of "$2")"
}

EDGE="$ROOT/edge"
mk_dir "$EDGE" "edge"

# --- 1. bulk tree: nested folders, files of known sizes, no links of any kind --------
BULK="$ROOT/bulk"
mk_dir "$BULK" "bulk"
made=0
folder_index=0
while [ "$made" -lt "$FILE_COUNT" ]; do
    a=$((folder_index % 20))
    b=$(( (folder_index / 20) % 50 ))
    c=$((folder_index / 1000))
    dir="$(printf '%s/d%02d/e%02d/f%04d' "$BULK" "$a" "$b" "$c")"
    mk_dir "$dir" "bulk"
    in_folder=$((FILE_COUNT - made)); [ "$in_folder" -gt "$FILES_PER_FOLDER" ] && in_folder=$FILES_PER_FOLDER
    f_bytes=0; f_alloc=0
    i=0
    while [ "$i" -lt "$in_folder" ]; do
        idx=$((made + i))
        size=$(( (idx % 50) * 1024 ))
        name="$(printf 'file%07d.dat' "$idx")"
        if [ "$size" -gt 0 ]; then printf '%s' "${BLOB:0:$size}" > "$dir/$name"; else : > "$dir/$name"; fi
        f_bytes=$((f_bytes + size))
        if [ "$size" -gt 0 ]; then f_alloc=$((f_alloc + ( (size + CLUSTER_SIZE - 1) / CLUSTER_SIZE ) * CLUSTER_SIZE)); fi
        i=$((i + 1))
    done
    stat_add bulk files "$in_folder"; stat_add bulk bytes "$f_bytes"; stat_add bulk alloc "$f_alloc"
    made=$((made + in_folder))
    folder_index=$((folder_index + 1))
    if [ $((folder_index % 100)) -eq 0 ]; then echo "bulk: $made / $FILE_COUNT files"; fi
done

# --- 2. edge cases -----------------------------------------------------------------
# Unicode names (UTF-8 bytes written as escapes so the script itself stays ASCII)
mk_dir "$EDGE/unicode" "edge/unicode"
mk_file "$EDGE/unicode/"$'caf\xc3\xa9.txt' 1024 "edge/unicode"
mk_file "$EDGE/unicode/"$'\xe6\x97\xa5\xe6\x9c\xac\xe8\xaa\x9e.txt' 1024 "edge/unicode"
mk_file "$EDGE/unicode/"$'r\xc3\xa9sum\xc3\xa9 \xe2\x98\x83.txt' 1024 "edge/unicode"
INVALID_UTF8=0
if ( : > "$EDGE/unicode/"$'bad-\xff-name.txt' ) 2>/dev/null; then
    INVALID_UTF8=1
    stat_add "edge/unicode" files 1   # empty file, 0 bytes
fi

# Very long name (255 bytes, the limit for one name)
mk_dir "$EDGE/longname" "edge/longname"
LONG_NAME="$(printf 'n%.0s' $(seq 1 251)).txt"
mk_file "$EDGE/longname/$LONG_NAME" 2048 "edge/longname"

# Path over 300 characters
deep="$EDGE/longpath"
seg="segment_xxxxxxxxxxxxxxxxxxxx"
while [ "${#deep}" -lt 300 ]; do deep="$deep/$seg"; done
mk_dir "$deep" "edge/longpath"
mk_file "$deep/deep.dat" 4096 "edge/longpath"

# Symlink loop: loop/a/back -> loop (a scanner that follows links never ends)
mk_dir "$EDGE/loop/a" "edge/loop"
mk_file "$EDGE/loop/a/inside.dat" 8192 "edge/loop"
LOOP_MADE=0
if ln -s "$EDGE/loop" "$EDGE/loop/a/back" 2>/dev/null; then LOOP_MADE=1; stat_add "edge/loop" links 1; else echo "warning: could not create the symlink loop" >&2; fi

# Symbolic links: one to a directory, one to a file
mk_dir "$EDGE/symlinks/real" "edge/symlinks"
mk_file "$EDGE/symlinks/real/file.dat" 3072 "edge/symlinks"
DIRLINK_MADE=0; FILELINK_MADE=0
if ln -s "$EDGE/symlinks/real" "$EDGE/symlinks/dirlink" 2>/dev/null; then DIRLINK_MADE=1; stat_add "edge/symlinks" links 1; fi
if ln -s "$EDGE/symlinks/real/file.dat" "$EDGE/symlinks/filelink" 2>/dev/null; then FILELINK_MADE=1; stat_add "edge/symlinks" links 1; fi

# Hard link: two names, one file (same device and inode, counted once)
mk_dir "$EDGE/hardlink" "edge/hardlink"
mk_file "$EDGE/hardlink/original.dat" 16384 "edge/hardlink"
HARDLINK_MADE=0
if ln "$EDGE/hardlink/original.dat" "$EDGE/hardlink/linked.dat" 2>/dev/null; then HARDLINK_MADE=1; stat_add "edge/hardlink" extra 1; else echo "warning: could not create the hard link" >&2; fi

# Empty folder
mk_dir "$EDGE/empty" "edge/empty"

# One folder with many files (default 100,000, the figure in plan/specs.md)
mk_dir "$EDGE/many" "edge/many"
i=0
while [ "$i" -lt "$MANY_COUNT" ]; do
    : > "$EDGE/many/$(printf 'm%06d.dat' "$i")"
    i=$((i + 1))
    if [ $((i % 20000)) -eq 0 ]; then echo "many: $i / $MANY_COUNT files"; fi
done
stat_add "edge/many" files "$MANY_COUNT"

# Fake system and cloud folders (plain folders for the skip-rule tests)
mk_dir "$ROOT/FakeWindows/WinSxS" "FakeWindows"
mk_file "$ROOT/FakeWindows/system.dat" 32768 "FakeWindows"
mk_file "$ROOT/FakeWindows/WinSxS/component.dat" 32768 "FakeWindows"
mk_dir "$ROOT/FakeOneDrive" "FakeOneDrive"
mk_file "$ROOT/FakeOneDrive/placeholder.dat" 5120 "FakeOneDrive"

# Folder without access (done last so this script never reads it back). Root ignores file modes.
mk_dir "$EDGE/noaccess" "edge/noaccess"
mk_file "$EDGE/noaccess/secret.dat" 1024 "edge/noaccess"
NOACCESS_DENIED=0
if [ "$(id -u)" -eq 0 ]; then
    echo "warning: running as root, so mode 000 does not deny access; noaccess is not enforced" >&2
else
    chmod 000 "$EDGE/noaccess" && NOACCESS_DENIED=1
fi

# --- 3. expected.json -------------------------------------------------------------
tf=0; tfi=0; tb=0; ta=0; tl=0; te=0
for k in $KEYS; do
    tf=$((tf + $(stat_get "$k" folders))); tfi=$((tfi + $(stat_get "$k" files)))
    tb=$((tb + $(stat_get "$k" bytes))); ta=$((ta + $(stat_get "$k" alloc)))
    tl=$((tl + $(stat_get "$k" links))); te=$((te + $(stat_get "$k" extra)))
done
den_files=$tfi; den_bytes=$tb; den_alloc=$ta
if [ "$NOACCESS_DENIED" -eq 1 ]; then
    den_files=$((tfi - $(stat_get edge/noaccess files)))
    den_bytes=$((tb - $(stat_get edge/noaccess bytes)))
    den_alloc=$((ta - $(stat_get edge/noaccess alloc)))
fi

b2j() { if [ "$1" -eq 1 ]; then printf true; else printf false; fi; }
json_escape() { printf '%s' "$1" | sed -e 's/\\/\\\\/g' -e 's/"/\\"/g'; }
stat_json() { # folders files bytes alloc links extra
    printf '{ "folders": %d, "files": %d, "bytes": %d, "allocatedBytesEstimate": %d, "links": %d, "extraHardLinkNames": %d }' "$1" "$2" "$3" "$4" "$5" "$6"
}

write_expected() { # expectedJsonBytes
    {
        printf '{\n'
        printf '  "generator": "make-test-tree",\n'
        printf '  "script": "make-test-tree.sh",\n'
        printf '  "schema": 2,\n'
        printf '  "root": "%s",\n' "$(json_escape "$ROOT")"
        printf '  "createdAt": "%s",\n' "$(date +%Y-%m-%dT%H:%M:%S)"
        printf '  "parameters": { "fileCount": %d, "filesPerFolder": %d, "manyCount": %d },\n' "$FILE_COUNT" "$FILES_PER_FOLDER" "$MANY_COUNT"
        printf '  "clusterSize": %d,\n  "clusterSizeSource": "%s",\n' "$CLUSTER_SIZE" "$CLUSTER_SOURCE"
        printf '  "features": { "symlinkLoopCreated": %s, "directorySymlinkCreated": %s, "fileSymlinkCreated": %s, "hardLinkCreated": %s, "noAccessFolderDenied": %s, "invalidUtf8NameCreated": %s },\n' \
            "$(b2j $LOOP_MADE)" "$(b2j $DIRLINK_MADE)" "$(b2j $FILELINK_MADE)" "$(b2j $HARDLINK_MADE)" "$(b2j $NOACCESS_DENIED)" "$(b2j $INVALID_UTF8)"
        printf '  "expectedJsonBytes": %d,\n' "$1"
        printf '  "counts": %s,\n' "$(stat_json "$tf" "$tfi" "$tb" "$ta" "$tl" "$te")"
        printf '  "scanWhenNoAccessDenied": { "folders": %d, "files": %d, "bytes": %d, "allocatedBytesEstimate": %d },\n' "$tf" "$den_files" "$den_bytes" "$den_alloc"
        printf '  "topLevel": {\n'
        first=1
        for top in bulk edge FakeOneDrive FakeWindows; do
            sf=0; sfi=0; sb=0; sa=0; sl=0; se=0
            for k in $KEYS; do
                case "$k" in "$top"|"$top"/*)
                    sf=$((sf + $(stat_get "$k" folders))); sfi=$((sfi + $(stat_get "$k" files)))
                    sb=$((sb + $(stat_get "$k" bytes))); sa=$((sa + $(stat_get "$k" alloc)))
                    sl=$((sl + $(stat_get "$k" links))); se=$((se + $(stat_get "$k" extra))) ;;
                esac
            done
            [ "$first" -eq 1 ] || printf ',\n'; first=0
            printf '    "%s": %s' "$top" "$(stat_json "$sf" "$sfi" "$sb" "$sa" "$sl" "$se")"
        done
        printf '\n  },\n  "perFolder": {\n'
        first=1
        for k in $(printf '%s\n' $KEYS | sort); do
            [ "$first" -eq 1 ] || printf ',\n'; first=0
            printf '    "%s": %s' "$k" "$(stat_json "$(stat_get "$k" folders)" "$(stat_get "$k" files)" "$(stat_get "$k" bytes)" "$(stat_get "$k" alloc)" "$(stat_get "$k" links)" "$(stat_get "$k" extra)")"
        done
        printf '\n  },\n  "notes": [\n'
        printf '    "Keys use / as the separator on this platform (the Windows script writes backslashes).",\n'
        printf '    "Logical sizes (bytes) are exact: bulk files are (index mod 50) KB; other sizes are listed in the script.",\n'
        printf '    "allocatedBytesEstimate rounds each file up to clusterSize; empty files count 0. It is an estimate: compare logical sizes exactly and allocated sizes with tolerance.",\n'
        printf '    "folders does not include the root folder itself. files counts regular files only, each hard-linked file once; extraHardLinkNames is the number of additional names for those files. A scan that lists every name sees files + extraHardLinkNames file entries but must add the size once.",\n'
        printf '    "links (symbolic links) are listed by a scan as items of size 0 and are not followed; they are in neither folders nor files nor bytes.",\n'
        printf '    "expected.json is itself a file in the root, so a scan of the root finds one file more than counts.files and expectedJsonBytes more than counts.bytes (also in scanWhenNoAccessDenied). Per-folder entries are not affected.",\n'
        printf '    "edge/noaccess/secret.dat (1 KB) cannot be read when features.noAccessFolderDenied is true; use scanWhenNoAccessDenied for that case.",\n'
        printf '    "edge/unicode holds one extra empty file with an invalid UTF-8 name when features.invalidUtf8NameCreated is true; it is counted in files.",\n'
        printf '    "No hard links or links of any kind exist below bulk/, FakeWindows/ and FakeOneDrive/, so those totals can be compared with the file manager (du --apparent-size or Get Info), apart from allocation rounding.",\n'
        printf '    "FakeOneDrive/placeholder.dat is an ordinary file; the cloud-folder rule needs a core test with supplied paths."\n'
        printf '  ]\n}\n'
    } > "$ROOT/expected.json"
}

# expected.json contains its own size, so write until the number settles
size=0
pass=0
while [ "$pass" -lt 4 ]; do
    write_expected "$size"
    new_size="$(wc -c < "$ROOT/expected.json" | tr -d ' ')"
    [ "$new_size" -eq "$size" ] && break
    size="$new_size"
    pass=$((pass + 1))
done

echo "Done. $tf folders, $tfi files, $tb bytes under $ROOT"
echo "To remove: $0 --root \"$ROOT\" --cleanup"
