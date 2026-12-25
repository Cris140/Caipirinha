#!/bin/sh
# Compiles this folder into the second set of replacements (CAIPI_TITLE_TASKS, item `shaders`;
# crates/caipi-gpu/src/shader_replace.rs `with_second`), with the flags of apps/caipi/build.rs:
#   sh build.sh <out>/shader-replace-tasks [more dxc arguments, such as -DRAY_BIN_WAVES=2]
# The folder goes beside the first set's. DXC names the compiler, else the Windows Kits' newest.
set -e
here=$(cd "$(dirname "$0")" && pwd)
out=$1
shift
dxc=${DXC:-$(ls -d "/c/Program Files (x86)/Windows Kits/10/bin/"*/x64/dxc.exe | tail -1)}
mkdir -p "$out/heap-2097152"
cp "$here"/*.direct "$here"/*.user "$out/"
for source in "$here"/*.compute.hlsl; do
    name=$(basename "$source" .hlsl).dxil
    for heap in 1000000:"$out/$name" 2097152:"$out/heap-2097152/$name"; do
        "$dxc" -nologo -T cs_6_6 -E main -HV 2021 -O3 -Qstrip_reflect "-DCAIPI_VIEW_HEAP_SIZE=${heap%%:*}u" "$@" \
            -I "$here/../replace" "$source" -Fo "${heap#*:}"
    done
done
