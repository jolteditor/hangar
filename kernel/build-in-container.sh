# Run by build.sh, in the folder of the kernel's source.
set -eu
architecture=$1
case $architecture in
aarch64) arch=arm64 compiler=aarch64-linux-gnu ;;
x86_64) arch=x86_64 compiler=x86_64-linux-gnu ;;
*) echo "There is no kernel for $architecture" >&2; exit 1 ;;
esac

build() { make --silent ARCH=$arch CROSS_COMPILE=$compiler- "$@"; }
merge() { ./scripts/kconfig/merge_config.sh -m -O "$1" "$1/.config" /kernel/box.config "/kernel/box-$arch.config" > /dev/null 2>&1; }

# Every option at its default with ours over it, for the second check below.
mkdir /defaults
build O=/defaults alldefconfig
merge /defaults
build O=/defaults olddefconfig
rm -rf include/config include/generated
build tinyconfig
merge .
build olddefconfig
cat /kernel/box.config "/kernel/box-$arch.config" > /tmp/wanted

# An option that is unknown, or whose conditions aren't met, is dropped without a word.
problems=$(
    sed -n 's/^\(CONFIG_[^=]*=.*\)$/\1/p' /tmp/wanted | while read -r option; do
        grep -qxF "$option" .config || echo "  $option was asked for and is missing"
    done
    sed -n 's/^# \(CONFIG_[^ ]*\) is not set$/\1/p' /tmp/wanted | while read -r option; do
        ! grep -q "^$option=" .config || echo "  $option was not wanted and is set"
    done
    # tinyconfig turns off whatever has a prompt. What is on by default has to be turned on or named as off, so
    # that somebody has looked at it.
    sed -n 's/=y$//p' /defaults/.config | while read -r option; do
        grep -qx -e "$option=y" .config || grep -qx -e "# $option is not set" /tmp/wanted || echo "  $option is on by default"
    done
    sed -n 's/^\(.*\)=m$/  \1 is a module/p' .config
)
if [ -n "$problems" ]; then
    printf 'The options need a look:\n%s\n' "$problems" >&2
    exit 1
fi
cp .config /out/config
[ -z "$CHECK" ] || exit 0

# libkrun loads a plain image on arm64, and an ELF file on x86-64.
if [ $arch = arm64 ]; then
    build -j"$(nproc)" Image
    cp arch/arm64/boot/Image /out/kernel.new
else
    build -j"$(nproc)" vmlinux
    $compiler-objcopy --strip-debug vmlinux /out/kernel.new
fi
mv /out/kernel.new /out/kernel
echo "Built $(build kernelrelease) for $architecture, $(stat -c %s /out/kernel) bytes"
