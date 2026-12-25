//! How busy the card is with this process, by the system's own count: the time each of the card's engines ("nodes": for graphics, for compute, for
//! copies) ran work of the process, which the task manager's figures are made of. For the native renderer (`crate::native`), whose lists the
//! layer's clock (`crate::host` `card_clock_line`) does not see.
//!
//! It costs a few system calls for each question and nothing for a list or a draw. The share is the busiest engine's, as the task manager has it:
//! two that run side by side do not add up.
use std::sync::{Mutex, PoisonError};
use std::time::Instant;

use windows::Wdk::Graphics::Direct3D::*;
use windows::Win32::Foundation::{HANDLE, LUID};
use windows::Win32::System::Threading::GetCurrentProcess;

/// The engines' times when they were last asked for, in units of 100 ns.
struct Last {
    card: LUID,
    at: Instant,
    ran: Vec<i64>,
}

static LAST: Mutex<Option<Last>> = Mutex::new(None);

/// The card's busy share since the last question, in percent. None: the first question, or the system does not say.
pub(crate) fn percent() -> Option<f64> {
    // SAFETY: a plain query on the live device.
    let card = unsafe { crate::host::host()?.device.GetAdapterLuid() };
    since_last(&mut LAST.lock().unwrap_or_else(PoisonError::into_inner), card)
}

fn since_last(last: &mut Option<Last>, card: LUID) -> Option<f64> {
    let (at, ran) = (Instant::now(), ran(card)?);
    let before = last.replace(Last { card, at, ran: ran.clone() })?;
    let of = at.duration_since(before.at).as_nanos() as f64 / 100.0;
    if before.card != card || before.ran.len() != ran.len() || of <= 0.0 {
        return None;
    }
    let most = ran.iter().zip(&before.ran).map(|(now, then)| now - then).max()?;
    Some((most as f64 / of * 100.0).clamp(0.0, 100.0))
}

fn ask(kind: D3DKMT_QUERYSTATISTICS_TYPE, card: LUID, process: HANDLE, node: u32) -> Option<D3DKMT_QUERYSTATISTICS_RESULT> {
    let mut query = D3DKMT_QUERYSTATISTICS { Type: kind, AdapterLuid: card, hProcess: process, ..Default::default() };
    query.Anonymous.QueryProcessNode = D3DKMT_QUERYSTATISTICS_QUERY_NODE { NodeId: node };
    // SAFETY: the system writes its answer into the structure, which is ours and lives for the call.
    unsafe { D3DKMTQueryStatistics(&raw mut query) }.is_ok().then_some(query.QueryResult)
}

/// What each of the card's engines ran of this process so far.
fn ran(card: LUID) -> Option<Vec<i64>> {
    // SAFETY: a plain call; the answer to this question is about the card.
    let nodes = unsafe { ask(D3DKMT_QUERYSTATISTICS_ADAPTER, card, HANDLE::default(), 0)?.AdapterInformation.NodeCount };
    let all: Vec<i64> = (0..nodes.min(64))
        // SAFETY: as above, about one of its engines and this process.
        .map(|node| unsafe { ask(D3DKMT_QUERYSTATISTICS_PROCESS_NODE, card, GetCurrentProcess(), node).map_or(0, |r| r.ProcessNodeInformation.RunningTime) })
        .collect();
    (!all.is_empty()).then_some(all)
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Graphics::Direct3D12::*;

    /// A card with nothing to do is hardly busy, one that copies all the time is nearly all of it.
    #[test]
    fn the_systems_count_goes_with_the_work() {
        let Some(host) = crate::host::host() else { return };
        // SAFETY: plain creations and calls on live objects; the buffers are the test's alone.
        unsafe {
            let card = host.device.GetAdapterLuid();
            let device = &host.device;
            let queue: ID3D12CommandQueue = device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC::default()).unwrap();
            let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
            let allocator: ID3D12CommandAllocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).unwrap();
            let list: ID3D12GraphicsCommandList = device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None).unwrap();
            let bytes = 256u64 << 20;
            let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
            let desc = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                Width: bytes,
                Height: 1,
                DepthOrArraySize: 1,
                MipLevels: 1,
                SampleDesc: windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                ..Default::default()
            };
            let made = || {
                let mut buffer: Option<ID3D12Resource> = None;
                device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_COMMON, None, &mut buffer).unwrap();
                buffer.unwrap()
            };
            let (from, to) = (made(), made());
            (0..60).for_each(|_| list.CopyBufferRegion(&to, 0, &from, 0, bytes));
            list.Close().unwrap();
            let mut last = None;
            assert_eq!(since_last(&mut last, card), None, "nothing to compare with yet");
            std::thread::sleep(std::time::Duration::from_millis(300));
            let idle = since_last(&mut last, card).expect("the system's count");
            let list: ID3D12CommandList = windows::core::Interface::cast(&list).unwrap();
            let began = Instant::now();
            let mut turn = 0;
            while began.elapsed().as_millis() < 400 {
                turn += 1;
                queue.ExecuteCommandLists(&[Some(list.clone())]);
                queue.Signal(&fence, turn).unwrap();
                fence.SetEventOnCompletion(turn, HANDLE::default()).unwrap();
            }
            let busy = since_last(&mut last, card).expect("the system's count");
            println!("idle {idle:.1} %, busy {busy:.1} % ({turn} turns)");
            assert!(busy > 50.0 && busy > idle + 30.0, "idle {idle}, busy {busy}");
        }
    }
}
