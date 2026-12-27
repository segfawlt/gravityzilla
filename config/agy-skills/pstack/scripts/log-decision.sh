#!/usr/bin/env bash
# Append one sanitized TSV decision row for show-me-your-work / figure-it-out / hillclimb.
# Usage: ~/.gemini/config/skills/pstack/scripts/log-decision.sh <tsv_path> <phase> <decision> <why> <evidence> <result>

set -euo pipefail

if [ "$#" -ne 6 ]; then
  echo "Usage: $0 <tsv_path> <phase> <decision> <why> <evidence> <result>" >&2
  exit 1
fi

TSV_PATH="$1"
shift

sanitize_cell() {
  local val="$1"
  val="${val//$'\t'/ }"
  val="${val//$'\r'/ }"
  val="${val//$'\n'/ }"
  case "$val" in
    =*|+*=*|-*|\@*)
      val="'$val"
      ;;
  esac
  printf '%s' "$val"
}

mkdir -p "$(dirname "$TSV_PATH")"
if [ ! -f "$TSV_PATH" ]; then
  printf 'ts\tphase\tdecision\twhy\tevidence\tresult\n' >"$TSV_PATH"
fi

TS="$(date -u +"%Y-%m-%dT%H:%M:%SZ")"
PHASE="$(sanitize_cell "$1")"
DECISION="$(sanitize_cell "$2")"
WHY="$(sanitize_cell "$3")"
EVIDENCE="$(sanitize_cell "$4")"
RESULT="$(sanitize_cell "$5")"

printf '%s\t%s\t%s\t%s\t%s\t%s\n' "$TS" "$PHASE" "$DECISION" "$WHY" "$EVIDENCE" "$RESULT" >>"$TSV_PATH"
