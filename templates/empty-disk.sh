#!/bin/sh
# Makes empty-disk.zst, the empty file system that a VM's disks begin with: templates/empty-disk.sh
#
# macOS can't make one. It grows to the size of its disk when it is first mounted, which needs `meta_bg`. The file has
# only the blocks that aren't empty, each after its number (4 bytes, from the lowest).
set -eu
cd "$(dirname "$0")"
exec docker run --rm --interactive --volume "$PWD:/out" debian:trixie-slim sh -eu <<'END'
apt-get update -qq
apt-get install -y -qq --no-install-recommends e2fsprogs python3-minimal zstd > /dev/null 2>&1
truncate -s 1G /disk
mke2fs -q -t ext4 -b 4096 -I 256 -i 16384 -m 0 -J size=256 -E lazy_itable_init=1,lazy_journal_init=1,nodiscard \
    -O '64bit,meta_bg,metadata_csum,^orphan_file,^resize_inode' /disk
python3 - <<'PYTHON'
with open("/disk", "rb") as disk, open("/blocks", "wb") as blocks:
    number = 0
    while block := disk.read(4096):
        if any(block):
            blocks.write(number.to_bytes(4, "little") + block)
        number += 1
PYTHON
zstd -q -19 -f /blocks -o /out/empty-disk.zst
END
