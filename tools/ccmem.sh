#!/bin/bash
# What the Desktop holds in memory: tools/ccmem.sh [LABEL] (tools/README.md). Reads /proc and the cgroup only.
# One line per process in cc-desktop plus cc-panels: PSS and swapped (MB), and how many glibc malloc
# arenas it has with how much of them is resident. Then the cgroup's totals.
L=${1:-now}
cg=/sys/fs/cgroup$(systemctl --user show -p ControlGroup --value cc-desktop)
P=$(for p in $(pgrep -x cc-panels); do case $(readlink /proc/$p/exe) in */target/release/cc-panels) echo $p ;; esac; done | head -1)
echo "$L $(date '+%F %T')"
for p in $(cat "$cg/cgroup.procs" 2>/dev/null) $P; do
  # a glibc arena is an anonymous mapping of 60-64 MB (HEAP_MAX_SIZE, less what's PROT_NONE)
  awk -v c="$(cat /proc/$p/comm)" '
    /^[0-9a-f]+-[0-9a-f]+ / { split($1, a, "-"); kb = (strtonum("0x" a[2]) - strtonum("0x" a[1])) / 1024; anon = ($6 == "") }
    /^Rss:/ { if (anon && kb >= 60000 && kb <= 65536) { n++; r += $2 } }
    /^Pss:/ { pss += $2 } /^SwapPss:/ { sw += $2 }
    END { if (NR) printf "%8.0f %8.0f %4d %6.0f  %s\n", pss / 1024, sw / 1024, n, r / 1024, c }' /proc/$p/smaps 2>/dev/null
done | sort -rn | awk 'BEGIN { print "  PSS MB  swap MB arenas res MB  process" } { print; p += $1; s += $2 } END { printf "%8.0f %8.0f  total\n", p, s }'
[ -r "$cg/memory.current" ] && echo "cc-desktop cgroup: $(( $(cat $cg/memory.current) >> 20 )) MB, swap $(( $(cat $cg/memory.swap.current) >> 20 )) MB"
