# Replacements kept out of the build

HLSL replacements for hot compute programs that are **not exact**: they have no `precise` (940c
keeps it in 38 places) and are hand readings of the console programs, so the host compiler may fuse
and reorder their arithmetic. `apps/caipi/build.rs` does not compile this folder (it compiles
`shaders/replace` only, and panics on a subfolder there), and no run uses these files unless its
`CAIPI_SHADER_REPLACE` names a folder holding their containers. The rules of `shaders/replace/README.md`
hold for them: each binds only the interface of the program's translation.

| File | Program | Bindings |
|---|---|---|
| `87df99711607dd60`, `8bbcbda6008eaa37`, `776d835da5ffa646` (`cs_gather_classified.hlsli`, classes 19, 2, 18) | CS_Gather_Classified (volumetric fog, clouds, haze) | this tree's |
| `940c2635dc1312f4` | CS_FinalGather_1_1_1_0 (indirect light, SSS/translucent tiles) | this tree's |
| `2dc364df5d3278b8` | CS_FinalGather_0_1_1_0 (indirect light) | through `lists_bindings.hlsli` |
| `34fb51b8a0312e82` | CS_ScreenProbes_TemporalResolve_ReflectiveCaustics (indirect light history) | through `lists_bindings.hlsli` |
| `f0c91b4d2578f5bf` | CS_GenerateMaterialMasks | through `lists_bindings.hlsli` |

The last three were written for promoted bindings (root CBVs `b128..`, root SRVs `t128..`,
table views in `space2`, alignment biases in `ud[1].w`), which this tree does not have. Their
bindings read each of those views from the table entry their sidecars name, as this
tree's translation reads it (constant and raw views by the top bit of their list dword, the others as
slots), with the translation's view types (integer where it reads or writes a view as integers).

## Compiling

By hand, as `build.rs` compiles `shaders/replace`, once per heap layout, with `shaders/replace` on the
include path (for `view_heap_layout.hlsli`):

```
dxc -nologo -T cs_6_6 -E main -HV 2021 -O3 -Qstrip_reflect -DCAIPI_VIEW_HEAP_SIZE=1000000u -I shaders/replace <hash>.compute.hlsl -Fo <folder>/<hash>.compute.dxil
dxc -nologo -T cs_6_6 -E main -HV 2021 -O3 -Qstrip_reflect -DCAIPI_VIEW_HEAP_SIZE=2097152u -I shaders/replace <hash>.compute.hlsl -Fo <folder>/heap-2097152/<hash>.compute.dxil
```

`<folder>` is a copy of a build's `shader-replace` folder (its containers, `heap-2097152/` and
declarations), so the run keeps every other replacement; the wide variant is needed too, or the whole
run falls back to the 1,000,000-slot heap.
