#!/bin/sh
# Makes empty-disk.zst, the empty file system that a VM's disks begin with: templates/empty-disk.sh
#
# macOS can't make one. It is as large as the disks (`SIZE` in crates/hangar-bay/src/vm/disk.rs), as growing it takes
# seconds. It could still grow, which needs `meta_bg`. The file has only the blocks that aren't empty, each after its
# number (4 bytes, from the lowest).
set -eu
cd "$(dirname "$0")"
exec docker run --rm --interactive --volume "$PWD:/out" debian:trixie-slim sh -eu <<'END'
apt-get update -qq
apt-get install -y -qq --no-install-recommends e2fsprogs python3-minimal zstd > /dev/null 2>&1
truncate -s 1T /disk
mke2fs -q -t ext4 -b 4096 -I 256 -i 16384 -m 0 -J size=256 -E lazy_itable_init=1,lazy_journal_init=1,nodiscard \
    -O '64bit,meta_bg,metadata_csum,^orphan_file,^resize_inode' /disk
python3 - <<'PYTHON'
import os

with open("/disk", "rb") as disk, open("/blocks", "wb") as blocks:
    end = 0
    while True:
        try:
            start = os.lseek(disk.fileno(), end, os.SEEK_DATA)
        except OSError:  # Nothing but a hole is left.
            break
        end = os.lseek(disk.fileno(), start, os.SEEK_HOLE)
        for place in range(start // 4096 * 4096, end, 4096):
            block = os.pread(disk.fileno(), 4096, place)
            if any(block):
                blocks.write((place // 4096).to_bytes(4, "little") + block)
PYTHON
zstd -q -19 -f /blocks -o /out/empty-disk.zst
END
