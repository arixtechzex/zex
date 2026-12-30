#!/bin/sh
# tools/ubsan.sh <new dir> <zex> [<part of a name>]
#
# Builds the programs of tests/run and tests/native with the undefined behaviour sanitizer
# (`-fsanitize=undefined` of clang or gcc) and runs them. They are built with --release
# unless `<name>.only` says debug. No program may cause a `runtime error` report: the C that
# zex generates must have no undefined behaviour. Each program must also build and end with
# the exit code of its test, because otherwise the run proves nothing. With the third
# argument only programs whose name contains it are used.
#
# First it builds a program that reads a number at an odd address in `unsafe` code. If the
# sanitizer does not report it, the sanitizer is not working, and nothing else would show
# that. The next program has C code that calls a function through a pointer of another type
# (`const` behind a pointer). Not every sanitizer checks this: gcc does not, and Apple's
# clang on ARM64 accepts the flag but does nothing. If there is no report, the script says
# that function types are NOT CHECKED, at once and in the last line, and continues. With
# clang on Linux the report is required, and the script stops without it.
#
# Run it from the root of a clone. <new dir> must not exist; everything is written there.
# $JOBS programs run at a time (4). If $LIM is set, it is a Perl script that runs every
# program with limits on time and memory. Exit 0 = no report, 1 = a report, or a program
# that fails its test, 2 = wrong use, no sanitizer, or no program.
out="$1"; zex="$2"; part="$3"; jobs="${JOBS:-4}"
[ -n "$out" ] && [ -n "$zex" ] && [ -d tests/run ] && [ -d tests/native ] || {
  echo "usage (from the root of a clone): tools/ubsan.sh <new dir> <zex> [<part of a name>]"
  exit 2
}
[ -e "$out" ] && { echo "$out is there already: give a new directory"; exit 2; }
[ -f "$zex" ] && [ -x "$zex" ] || { echo "$zex is not a program"; exit 2; }
zex="$(cd "$(dirname "$zex")" && pwd)/$(basename "$zex")"
mkdir -p "$out" && out="$(cd "$out" && pwd)" || exit 2
root="$(pwd)"
ZEX_CFLAGS="-fsanitize=undefined"; export ZEX_CFLAGS
run() { s="$1"; shift; if [ -n "$LIM" ]; then /usr/bin/perl "$LIM" "$s" "$@"; else "$@"; fi; }
said() { grep -a "runtime error" "$1"; }

# Check that the sanitizer works.
mkdir "$out/first"
cat > "$out/first/reads_at_odd.zex" <<'END'
import core.ptr
import std.env
fc main() {
    var a: [u64; 4] = [1, 2, 3, 4]
    fix n = env.args().len() + 1
    unsafe { print(ptr.of(mut a).cast<u8>().offset(n.to_isize()).cast<u64>().read()) }
}
END
ZEX_TARGET_DIR="$out/first/t" run 200 "$zex" build --release "$out/first/reads_at_odd.zex" \
  > "$out/first/exe" 2> "$out/first/build" || {
  echo "FAIL: the first program does not build"; cat "$out/first/build"; exit 2
}
run 60 "$(tail -1 "$out/first/exe")" > "$out/first/says" 2>&1
said "$out/first/says" > /dev/null || {
  echo "FAIL: the sanitizer does not report a number read at an odd address:"
  cat "$out/first/says"; exit 2
}

# Check whether it looks at function types.
mkdir -p "$out/first/types/src" "$out/first/types/c"
cat > "$out/first/types/zex.toml" <<'END'
[package]
name = "types"
version = "0.1.0"

[link]
c_sources = ["c/types.c"]
END
cat > "$out/first/types/src/main.zex" <<'END'
extern "C" { fc zex_ubsan_other_type(): i32 }
fc main() { unsafe { print(zex_ubsan_other_type()) } }
END
cat > "$out/first/types/c/types.c" <<'END'
static int first(const int *p) { return *p; }
int zex_ubsan_other_type(void) {
    int (*volatile f)(int *) = (int (*)(int *))first;
    int n = 7;
    return f(&n);
}
END
ZEX_TARGET_DIR="$out/first/t" run 200 "$zex" build --release "$out/first/types" \
  > "$out/first/types.exe" 2> "$out/first/types.build" || {
  echo "FAIL: the program with another type of function does not build"; cat "$out/first/types.build"; exit 2
}
run 60 "$(tail -1 "$out/first/types.exe")" > "$out/first/types.says" 2>&1
grep -q '^7$' "$out/first/types.says" || {
  echo "FAIL: the program with another type of function does not run:"; cat "$out/first/types.says"; exit 2
}
if grep -a "runtime error" "$out/first/types.says" | grep -q "incorrect function type"; then
  types="the types of functions were checked"
else
  types="the types of functions were NOT CHECKED: this sanitizer does not look at them"
  if [ "$(uname -s)" = Linux ] && "${CC:-cc}" --version 2>/dev/null | grep -q clang; then
    echo "FAIL: clang does not report a call through a pointer to another type of function:"
    cat "$out/first/types.says"; exit 2
  fi
fi
echo "ubsan: $types"

# The programs to run: single files and packages.
for p in tests/run/* tests/native/*; do
  case "$p" in *.zex) ;; *) [ -f "$p/zex.toml" ] || continue ;; esac
  case "$(basename "$p")" in *"$part"*) echo "$p" ;; esac
done > "$out/programs"
[ -s "$out/programs" ] || { echo "FAIL: no program"; exit 2; }

# The file with extra data for program $1: `x.<$2>` next to `x.zex`, or `expected.<$2>` in a package.
side() { if [ -d "$1" ]; then echo "$1/expected.$2"; else echo "${1%.zex}.$2"; fi; }

# one <program> <worker dir>: prints a line that starts with ok, skip or BAD.
one() {
  name="$1"; p="$root/$1"; w="$2"; code=0
  [ -f "$(side "$p" exit)" ] && code="$(tr -d ' \n' < "$(side "$p" exit)")"
  [ -f "$(side "$p" refused)" ] && { echo "skip $name: zex build refuses it, that is its test"; return; }
  [ "$code" = 2 ] && [ ! -f "$p/test.args" ] && { echo "skip $name: zex refuses it, that is its test"; return; }
  input=/dev/null; [ -f "$(side "$p" in)" ] && input="$(side "$p" in)"
  : > "$w/says"
  if [ -f "$p/test.args" ]; then
    # Runs `zex <args>` inside the package, for example `zex test`, which builds and runs.
    set --
    while IFS= read -r a || [ -n "$a" ]; do set -- "$@" "$a"; done < "$p/test.args"
    (cd "$p" && run 400 "$zex" "$@" < "$input" > "$w/says" 2>&1); rc=$?
  else
    mode=--release
    [ -f "$(side "$p" only)" ] && grep -q debug "$(side "$p" only)" && mode=
    run 400 "$zex" build $mode "$p" > "$w/exe" 2> "$w/build" || {
      echo "BAD $name: does not build: $(grep -a -m 1 error "$w/build")"; return
    }
    set --
    [ -f "$(side "$p" args)" ] &&
      while IFS= read -r a || [ -n "$a" ]; do set -- "$@" "$a"; done < "$(side "$p" args)"
    (cd "$w/cwd" && run 60 "$(tail -1 "$w/exe")" "$@" < "$input" > "$w/says" 2>&1); rc=$?
  fi
  if said "$w/says" > "$w/ub"; then
    echo "BAD $name: $(sed 's/.*runtime error/runtime error/' "$w/ub" | sort -u | sed 3q | tr '\n' ';')"
  elif [ "$rc" != "$code" ]; then
    echo "BAD $name: exit $rc, its test says $code"
  else
    echo "ok $name"
  fi
}

k=0
while [ $k -lt "$jobs" ]; do
  w="$out/w$k"; mkdir -p "$w/cwd"
  (
    ZEX_TARGET_DIR="$w/t"; export ZEX_TARGET_DIR
    i=0
    while IFS= read -r p <&3; do
      [ $((i % jobs)) = $k ] && one "$p" "$w" >> "$w/result"
      i=$((i + 1))
    done 3< "$out/programs"
  ) &
  k=$((k + 1))
done
wait
cat "$out"/w*/result | sort > "$out/result"
count() { grep -a -c "^$1 " "$out/result"; }
grep -a "^BAD " "$out/result"
n=$(wc -l < "$out/programs" | tr -d ' ')
echo "ubsan: $n programs, $(count ok) clean, $(count skip) skipped, $(count BAD) bad; $types"
[ "$(wc -l < "$out/result" | tr -d ' ')" = "$n" ] || { echo "FAIL: some programs have no result"; exit 1; }
[ "$(count BAD)" = 0 ] || exit 1
[ "$(count ok)" != 0 ] || { echo "FAIL: no program ran"; exit 2; }
