# Red and blue exchanged in tile memory (Turnip, 2026-12-31)

## What was seen

On an SM-S928B (Adreno 750, native iKernel engine, iOS 27.3) the Home Screen's wallpaper turned from blue to red after
some minutes in TikTok, and stayed red. The picture SpringBoard had stored of the same wallpaper before
(`PRBPosterExtensionDataStore/.../RuntimeSnapshot-*-home.atx`) was blue. Twelve points read from both pictures had red
and blue exchanged and green unchanged.

## Cause

Turnip renders a pass either in system memory or in tile memory (GMEM) and its autotuner picks one per pass, by load.
[Mesa overlay 0004](../../runtime/ikernel-gpuhost/patches/mesa/0004-turnip-gmem-mutable-swap.patch) stored every GMEM
attachment with the identity swap on the memory side (`tu_gmem_transfer_swap_fixup`), as if tile memory already held
a linear image's swapped bytes. The render backend ignores the swap in tile memory unless `MUTABLEEN` is set, which only
tiled images have. So each linear B8G8R8A8 attachment (an IOSurface) came out right from system memory and with red and
blue exchanged from tile memory.

The overlay now leaves the image's own swap on stores, as Mesa does, and a linear attachment that is loaded into tile memory
by draws is read with its own swap too. The rest of 0004 is unchanged: linear images are not mutable for tile memory
transfers, surfaces with no padding are moved over their exact texels, and memoryless attachments prefer tile memory.

## Test

[`turnip_swap.cc`](../../runtime/ikernel-gpuhost/tests/turnip_swap.cc) opens a Turnip library on the phone, draws known
colours into linear and tiled B8G8R8A8 and R8G8B8A8 images (a clear, a draw, a draw over a loaded picture, a pass that
reads its own attachment) in both modes and compares every texel. It runs beside a live session in a few seconds and
changes nothing outside its own process.

```sh
ndk=$ANDROID_NDK_ROOT
dest=$(mktemp -d)
for shader in turnip_swap.vert turnip_swap_draw.frag turnip_swap_read.frag; do
  "$ndk"/shader-tools/*/glslc -O -mfmt=c "runtime/ikernel-gpuhost/tests/$shader" -o "$dest/$shader.inc"
done
"$ndk"/toolchains/llvm/prebuilt/*/bin/aarch64-linux-android33-clang++ -std=c++17 -O2 -static-libstdc++ \
  -I"$dest" runtime/ikernel-gpuhost/tests/turnip_swap.cc -o "$dest/turnip_swap" -ldl
adb push "$dest/turnip_swap" /data/local/tmp/
adb shell "su -c '/data/local/tmp/turnip_swap /data/local/tmp/oneios/runtime/lib/libvulkan_freedreno.so'"
```

Results on the SM-S928B, 56 cases in each mode:

| Driver | System memory | Tile memory | Tile memory, loads and stores by draws |
| --- | --- | --- | --- |
| Runtime 0.1.129 | 56 right | 16 of 56 wrong: every linear B8G8R8A8 case, every texel drawn or cleared exchanged | 16 of 56 wrong, the same cases |
| Rebuilt with the revised 0004 | 56 right | 56 right | 56 right |

## Not covered

- The hosted XNU engine's copy, `userland/metal/turnip-gmem-mutable-swap.patch` (Mesa `cecc0e9`), still has the identity
  swap. It needs the same change and a phone boot of that engine.
- `LinearSwappedColorAttachments` in `userland/metal/ikernel-patches/metal2vulkan/0013` copies such targets on the Adreno 730
  because their colours were exchanged there. It looks like the same fault [guess]. It stays until the test above has
  run on an Adreno 730.
- The black pixels seen for a short time in the same session were not reproduced. Their cause is not known.
