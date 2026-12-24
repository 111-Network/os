#!/usr/bin/env bash
# verify/lib/result.sh — the harnesses' shared emitter (test system options.md §2 F3 phase 2, §3.4). Sourced by the
# files that define `ok`/`fail`; never run.
#
#   t111_result ok|FAIL|SKIPPED TEXT [REASON]
#
# With T111_RESULTS set (the test runner), appends one JSON line {"status","text"[,"phase"][,"reason"]} to that file;
# unset, does nothing. It never prints and never returns non-zero (callers run under `set -e`), so a harness's text
# output is the same either way. TEXT is cut the way the runner reads it off the log (first line, after the last \r,
# no trailing blanks), so an emitted FAIL matches its `FAIL:` line. The phase is $T111_PHASE, set by the harness.

# _t111_json STRING → $_T111_JSON, the body of a JSON string. Bytes from 0x80 up pass through.
_t111_json() {
  local LC_ALL=C s=$1 c hex
  s=${s//\\/\\\\}
  s=${s//\"/\\\"}
  while [[ $s =~ [[:cntrl:]] ]]; do
    c=${BASH_REMATCH[0]}
    printf -v hex '\\u%04x' "'$c"
    s=${s//"$c"/"$hex"}
  done
  _T111_JSON=$s
}

t111_result() {
  [ -n "${T111_RESULTS:-}" ] || return 0
  local LC_ALL=C status=$1 text=${2-} reason=${3-} line last
  text=${text%%$'\n'*}
  text=${text%"${text##*[!$'\r']}"}
  last=${text##*$'\r'}
  if [[ $last == *[![:space:]]* ]]; then text=$last; else text=${text//$'\r'/}; fi
  text=${text%"${text##*[![:space:]]}"}
  _t111_json "${text:0:4096}" # past the runner's 2 KB clip
  line="{\"status\":\"$status\",\"text\":\"$_T111_JSON\""
  if [ -n "${T111_PHASE:-}" ]; then
    _t111_json "$T111_PHASE"
    line+=",\"phase\":\"$_T111_JSON\""
  fi
  if [ -n "$reason" ]; then
    _t111_json "${reason:0:4096}"
    line+=",\"reason\":\"$_T111_JSON\""
  fi
  { printf '%s}\n' "$line" >>"$T111_RESULTS"; } 2>/dev/null || :
}
