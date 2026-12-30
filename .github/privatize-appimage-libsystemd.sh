#!/usr/bin/env bash
set -euo pipefail

appdir=${1:?Usage: privatize-appimage-libsystemd.sh APPDIR}
lib="$appdir/usr/lib/libsystemd.so.0"
[[ -f "$lib" ]] || exit 0

# Keep linuxdeploy's global library path from shadowing libsystemd for host tools.
private_dir="${lib%/*}/meetily-private"
mkdir -p -- "$private_dir"
find "$appdir/usr" -type f -print0 | while IFS= read -r -d '' file; do
    if ! dynamic=$(LC_ALL=C readelf -d -- "$file" 2>/dev/null) ||
        [[ "$dynamic" != *'Shared library: [libsystemd.so.0]'* ]]; then
        continue
    fi

    rpath_option=()
    if [[ "$dynamic" == *'(RPATH)'* && "$dynamic" != *'(RUNPATH)'* ]]; then
        rpath_option=(--force-rpath)
    fi
    relative_dir=$(realpath --relative-to="${file%/*}" -- "$private_dir")
    patchelf "${rpath_option[@]}" --add-rpath "\$ORIGIN/$relative_dir" "$file"
done

if [[ -L "$lib" ]]; then
    cp -pL -- "$lib" "$private_dir/"
    rm -- "$lib"
else
    mv -- "$lib" "$private_dir/"
fi
