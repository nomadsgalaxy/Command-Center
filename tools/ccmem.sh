#!/bin/bash
# What the Desktop holds in memory: tools/ccmem.sh [LABEL] (tools/README.md). Reads /proc and the cgroup only.
# One line per process in cc-desktop plus cc-panels: PSS and swapped (MB), and how many glibc malloc
# heaps (arenas) it has with how much of them is resident. Then the cgroup's totals.
L=${1:-now}
cg=$(systemctl --user show -p ControlGroup --value cc-desktop)
[ -n "$cg" ] || { echo "cc-desktop isn't running"; exit 1; }
cg=/sys/fs/cgroup$cg
# the real cc-panels, not its wrapper (a link to cc-home), dev build or installed
P=$(for p in $(pgrep -x cc-panels); do [ "$(basename "$(readlink /proc/$p/exe)")" = cc-panels ] && echo $p; done | head -1)
echo "$L $(date '+%F %T')"
for p in $(cat "$cg/cgroup.procs") $P; do
  # A glibc heap is one 64 MB mapping: the part it's grown into is rw-p and the rest PROT_NONE
  # (---p), two VMAs side by side, or one rw-p VMA once it's full. Both count, with the rw-p's Rss.
  awk -v c="$(cat /proc/$p/comm 2>/dev/null)" '
    /^[0-9a-f]+-[0-9a-f]+ / { split($1, a, "-"); s = strtonum("0x" a[1]); e = strtonum("0x" a[2]); anon = ($6 == ""); perm = $2 }
    /^Rss:/ { if (anon) { if (perm == "---p" && pe == s && pp == "rw-p" && e - ps == 67108864) { n++; r += prss }
                          else if (perm == "rw-p" && e - s == 67108864) { n++; r += $2 } }
              ps = s; pe = e; pp = anon ? perm : ""; prss = $2 }
    /^Pss:/ { pss += $2 } /^SwapPss:/ { sw += $2 }
    END { if (NR) printf "%8.0f %8.0f %4d %6.0f  %s\n", pss / 1024, sw / 1024, n, r / 1024, c }' /proc/$p/smaps 2>/dev/null
done | sort -rn | awk 'BEGIN { print "  PSS MB  swap MB heaps res MB  process" } { print; p += $1; s += $2 } END { printf "%8.0f %8.0f  total\n", p, s }'
echo "cc-desktop cgroup: $(( $(cat $cg/memory.current) >> 20 )) MB, swap $(( $(cat $cg/memory.swap.current) >> 20 )) MB"
