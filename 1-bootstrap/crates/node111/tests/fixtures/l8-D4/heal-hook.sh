#!/bin/sh
# Layer 8 row D4 (os/8-storage/README.md §3 J2, J8 row `state/heal/{run,inbox,undo}`; §21
# "Hand-off to Layer 9"; G13 (7)): a FAKE of Layer 9's shell hook, for node111's
# `--lib state::heal` tests only. The real hooks are Layer 9's (`111 heal-witness` from the
# unit's ExecStopPost=, the runit `finish` hook on Termux), built after its lock; nothing
# installs or runs this file.
#
# Usage: heal-hook.sh <state/heal dir> <code> [<signal>]
#   <code>    the daemon's exit status, or -1 when a signal ended it (runit's first argument)
#   <signal>  the signal's number, read only when <code> is -1
#
# One line per daemon exit, the code, the signal and the boot id, no free text (L9 §3.3 rule 4's
# format):
#   v1 boot=<32 hex|-> result=<exit|signal> code=<n|-> signal=<n|->
# An argument that is not 1 to 3 digits is written as `-`. An exit with status 75 (a store verb
# held node/lock, §13.2) is written with its code like any exit (`result=exit code=75`): the
# folder tells it apart by that code and never counts it as a crash. The newest 256 lines are
# kept through a temp file beside the inbox and a rename, made under umask 077 (0600); the rename
# runs only when every write succeeded, so a failed write never replaces the inbox with a cut
# file. With the directory missing nothing is written. The hook exits 0 whatever happens.

dir=${1:-}
arg_code=${2:-}
arg_sig=${3:-}
if [ -z "$dir" ] || [ ! -d "$dir" ]; then
	exit 0
fi
umask 077

result='exit'
code=-
sig=-
if [ "$arg_code" = "-1" ]; then
	result=signal
	case $arg_sig in
		'' | *[!0-9]* | ????*) ;;
		*) sig=$arg_sig ;;
	esac
else
	case $arg_code in
		'' | *[!0-9]* | ????*) ;;
		*) code=$arg_code ;;
	esac
fi

boot=$(tr -d '-' 2>/dev/null < /proc/sys/kernel/random/boot_id) || boot=
case $boot in
	'' | *[!0-9a-f]*) boot=- ;;
	????????????????????????????????) ;;
	*) boot=- ;;
esac

tmp="$dir/.inbox.tmp-$$"
if {
	if [ -f "$dir/inbox" ]; then tail -n 255 "$dir/inbox" || false; fi &&
		printf 'v1 boot=%s result=%s code=%s signal=%s\n' "$boot" "$result" "$code" "$sig"
} > "$tmp" 2>/dev/null && mv -f "$tmp" "$dir/inbox" 2>/dev/null; then
	:
else
	rm -f "$tmp" 2>/dev/null
fi
exit 0
