#!/bin/bash
# Replay a normalized tool plan inside an isolated task container.
set -u

INPUTS=/inputs
STEPS="$INPUTS/steps"

resolve_cwd() {
  local plan_cwd="$1"
  if [ -n "$plan_cwd" ] && [ -d "$plan_cwd" ]; then
    printf '%s\n' "$plan_cwd"
    return
  fi
  local candidate
  for candidate in /testbed /QwenPaw /vera /gentle-ai /arcadedb /nanobot; do
    if [ -d "$candidate" ]; then
      printf '%s\n' "$candidate"
      return
    fi
  done
  if [ -d /workspace ]; then
    local children=()
    local name
    for name in /workspace/*; do
      [ -d "$name" ] && children+=("$name")
    done
    if [ "${#children[@]}" -eq 1 ]; then
      printf '%s\n' "${children[0]}"
      return
    fi
    printf '%s\n' /workspace
    return
  fi
  printf '%s\n' /
}

bash_prefix() {
  if [ -f /opt/miniconda3/bin/activate ]; then
    printf '%s' 'source /opt/miniconda3/bin/activate && conda activate testbed >/dev/null 2>&1; '
  elif [ -f /opt/conda/bin/activate ]; then
    printf '%s' 'source /opt/conda/bin/activate && conda activate testbed >/dev/null 2>&1; '
  fi
}

sha256_file() {
  sha256sum "$1" | awk '{print $1}'
}

emit_step() {
  local id="$1" kind="$2" exit_code="$3" seconds="$4" digest="$5" preview_file="$6"
  local preview
  preview=$(head -c 2048 "$preview_file" | tr '\n\t\r' '   ' | tr -d '\000-\010\013\014\016-\037' | sed 's/\\/\\\\/g; s/"/\\"/g')
  printf 'STEP:{"exit": %s, "seconds": %s, "sha256": "%s", "preview": "%s", "id": "%s", "kind": "%s"}\n' \
    "$exit_code" "$seconds" "$digest" "$preview" "$id" "$kind"
}

run_bash() {
  local command="$1" cwd="$2" limit="$3" outfile="$4"
  local start end seconds code
  start=$(date +%s.%N)
  timeout --kill-after=5 "${limit}s" /bin/bash -lc "$(bash_prefix)$command" >"$outfile" 2>&1
  code=$?
  if [ "$code" -eq 124 ] || [ "$code" -eq 137 ]; then
    code=124
  fi
  end=$(date +%s.%N)
  seconds=$(awk -v s="$start" -v e="$end" 'BEGIN { printf "%.6f", e - s }')
  printf '%s %s\n' "$code" "$seconds"
}

apply_edit() {
  local path="$1" old_file="$2" new_file="$3" replace_all="$4" outfile="$5"
  if command -v python3 >/dev/null 2>&1; then
    python3 - "$path" "$old_file" "$new_file" "$replace_all" >"$outfile" 2>&1 <<'PY'
import pathlib, sys
path, old_file, new_file, replace_all = sys.argv[1:]
text = pathlib.Path(path).read_text(encoding="utf-8")
old = pathlib.Path(old_file).read_text(encoding="utf-8")
new = pathlib.Path(new_file).read_text(encoding="utf-8")
if old not in text:
    sys.stdout.write("old text not found")
    raise SystemExit(1)
updated = text.replace(old, new) if replace_all == "1" else text.replace(old, new, 1)
pathlib.Path(path).write_text(updated, encoding="utf-8")
sys.stdout.write("edited")
PY
    return $?
  fi
  perl - "$path" "$old_file" "$new_file" "$replace_all" >"$outfile" 2>&1 <<'PL'
use strict;
use warnings;
my ($path, $old_file, $new_file, $replace_all) = @ARGV;
sub slurp { local $/; open my $fh, "<:encoding(UTF-8)", $_[0] or die $!; return <$fh>; }
my $text = slurp($path);
my $old = slurp($old_file);
my $new = slurp($new_file);
if (index($text, $old) < 0) { print "old text not found"; exit 1; }
if ($replace_all eq "1") { $text =~ s/\Q$old\E/$new/g; }
else { $text =~ s/\Q$old\E/$new/; }
open my $out, ">:encoding(UTF-8)", $path or die $!;
print {$out} $text;
print "edited";
PL
}

apply_write() {
  local path="$1" content_file="$2" outfile="$3"
  mkdir -p "$(dirname "$path")"
  cp "$content_file" "$path"
  printf 'written' >"$outfile"
}

rewrite_path() {
  local value="$1"
  if [ -n "$plan_cwd" ] && [ "$plan_cwd" != "$cwd" ]; then
    value=${value//$plan_cwd/$cwd}
  fi
  printf '%s' "$value"
}

plan_cwd=$(cat "$INPUTS/cwd")
timeout_s=$(cat "$INPUTS/timeout")
cwd=$(resolve_cwd "$plan_cwd")
cd "$cwd"

count=$(cat "$INPUTS/count")
i=1
while [ "$i" -le "$count" ]; do
  idx=$(printf '%03d' "$i")
  id=$(cat "$STEPS/$idx.id")
  kind=$(cat "$STEPS/$idx.kind")
  outfile=$(mktemp)
  start=$(date +%s.%N)
  code=0
  if [ "$kind" = bash ]; then
    result=$(run_bash "$(rewrite_path "$(cat "$STEPS/$idx.command")")" "$cwd" "$timeout_s" "$outfile")
    code=${result%% *}
    seconds=${result##* }
  elif [ "$kind" = edit ]; then
    apply_edit "$(rewrite_path "$(cat "$STEPS/$idx.path")")" "$STEPS/$idx.old" "$STEPS/$idx.new" "$(cat "$STEPS/$idx.replace_all")" "$outfile"
    code=$?
    end=$(date +%s.%N)
    seconds=$(awk -v s="$start" -v e="$end" 'BEGIN { printf "%.6f", e - s }')
  elif [ "$kind" = write ]; then
    apply_write "$(rewrite_path "$(cat "$STEPS/$idx.path")")" "$STEPS/$idx.content" "$outfile"
    code=$?
    end=$(date +%s.%N)
    seconds=$(awk -v s="$start" -v e="$end" 'BEGIN { printf "%.6f", e - s }')
  elif [ "$kind" = skip ]; then
    cat "$STEPS/$idx.reason" >"$outfile"
    code=0
    seconds=0
  else
    printf 'unknown action kind: %s' "$kind" >"$outfile"
    code=1
    seconds=0
  fi
  emit_step "$id" "$kind" "$code" "$seconds" "$(sha256_file "$outfile")" "$outfile"
  rm -f "$outfile"
  i=$((i + 1))
done

outfile=$(mktemp)
result=$(run_bash "git diff --binary HEAD --" "$cwd" "$timeout_s" "$outfile")
code=${result%% *}
seconds=${result##* }
emit_step "git-diff" "git-diff" "$code" "$seconds" "$(sha256_file "$outfile")" "$outfile"
rm -f "$outfile"
