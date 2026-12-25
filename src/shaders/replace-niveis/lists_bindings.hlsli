// The bindings of this tree's interface for a replaced program whose views are read through the
// table lists (the translation a replacement takes its interface from; shaders/replace/README.md,
// "Descriptors"), for the files here written for promoted bindings (root CBVs b128.., root SRVs
// t128.., table views in space2, 2-bit alignment biases in ud[1].w), which this tree does not
// have: each one is read here from its table entry, as the translation reads it.

#ifndef CAIPI_NIVEIS_LISTS_BINDINGS_INCLUDED
#define CAIPI_NIVEIS_LISTS_BINDINGS_INCLUDED

#include "view_heap_layout.hlsli"

cbuffer UserData : register(b0, space0) { uint4 ud[2]; };

ByteAddressBuffer g_tables : register(t252, space1);
ByteAddressBuffer g_shifts : register(t253, space1);

// The translation's clamps: list loads and raw offsets below 2^31 - 64, the shift table's last
// slot (SLOT_STRIDES_COUNT - 1), heap-view offsets below CONSTANTS_REACH.
static const uint LIST_LOAD_LIMIT = 2147483584u;
static const uint SHIFT_LAST_SLOT = 2097151u;
static const uint HEAP_BYTES_LIMIT = 2147418112u;

// The dword of the list of `table` (a Table user-data dword) for the descriptor at byte
// `entry * 32` of the table.
uint list_word(uint table, uint entry)
{
    return g_tables.Load(min(((table + (entry << 5u)) >> 5u) << 2u, LIST_LOAD_LIMIT));
}

// The heap slot of a view the translation takes as a slot alone (its slot views).
uint view_slot(uint table, uint entry)
{
    return min(list_word(table, entry), NULL_SLOT);
}

// A constant view, or a buffer view read as raw bytes: with the top bit of its dword set
// (CONSTANTS_IN_HEAP, BYTES_IN_HEAP) its bytes lie at byte `dword << 4` of the heap view;
// otherwise in the raw view at the slot the dword names, from byte 0 for a constant view and
// from the slot's shift in t253 for a buffer view.
bool in_heap(uint w)
{
    return (w >> 31u) != 0u;
}

uint bytes_slot(uint table, uint entry)
{
    uint w = list_word(table, entry);
    return min(in_heap(w) ? HEAP_VIEW_SLOT : w, NULL_SLOT);
}

uint cbv_base(uint table, uint entry)
{
    uint w = list_word(table, entry);
    return in_heap(w) ? min(w << 4u, HEAP_BYTES_LIMIT) : 0u;
}

uint raw_base(uint table, uint entry)
{
    uint w = list_word(table, entry);
    return in_heap(w) ? min(w << 4u, HEAP_BYTES_LIMIT) : g_shifts.Load(min(w, SHIFT_LAST_SLOT) << 2u);
}

ByteAddressBuffer   heap_raw(uint i)  { ByteAddressBuffer r = ResourceDescriptorHeap[i]; return r; }
Buffer<float4>      heap_buf(uint i)  { Buffer<float4> r = ResourceDescriptorHeap[i]; return r; }
Texture2D<float4>   heap_tex(uint i)  { Texture2D<float4> r = ResourceDescriptorHeap[i]; return r; }
Texture2D<uint4>    heap_utex(uint i) { Texture2D<uint4> r = ResourceDescriptorHeap[i]; return r; }
RWTexture2D<float4> heap_rw(uint i)   { RWTexture2D<float4> r = ResourceDescriptorHeap[i]; return r; }
RWTexture2D<uint4>  heap_urw(uint i)  { RWTexture2D<uint4> r = ResourceDescriptorHeap[i]; return r; }

// Row `row` (16 bytes) of the constant view at `entry` of `table`.
uint4 cbv_row(uint table, uint entry, uint row)
{
    return heap_raw(bytes_slot(table, entry)).Load4(cbv_base(table, entry) + (row << 4u));
}

#endif
