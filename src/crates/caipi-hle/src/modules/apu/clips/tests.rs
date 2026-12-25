//! Every stream is compared, packet by packet and bit by bit, with a decoder
//! of its own that is given each of its packets, as the title's are without
//! the item. The packets are libopus', encoded here.

use std::ffi::{c_int, c_void};

use super::*;

unsafe extern "C" {
    fn opus_encoder_create(rate: c_int, channels: c_int, application: c_int, error: *mut c_int) -> *mut c_void;
    fn opus_encoder_ctl(st: *mut c_void, request: c_int, ...) -> c_int;
    fn opus_encode(st: *mut c_void, pcm: *const i16, frames: c_int, data: *mut u8, len: c_int) -> c_int;
    fn opus_encoder_destroy(st: *mut c_void);
}

struct Random(u64);

impl Random {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }

    /// Below `end`.
    fn below(&mut self, end: usize) -> usize {
        (self.next() >> 16) as usize % end
    }

    fn one_in(&mut self, n: usize) -> bool {
        self.below(n) == 0
    }
}

type Clip = Vec<Vec<u8>>;

/// `len` packets of a sound of its own: tones, noise and silence, with the
/// encoder's mode, rate, bandwidth, channels and packet length changing on
/// the way.
fn encoded(random: &mut Random, len: usize) -> Clip {
    let channels = 1 + random.below(2);
    // OPUS_APPLICATION_VOIP, _AUDIO, _RESTRICTED_LOWDELAY.
    let application = [2048, 2049, 2051][random.below(3)];
    let mut error = 0;
    // SAFETY: supported arguments and a place for the error.
    let st = unsafe { opus_encoder_create(48_000, channels as c_int, application, &mut error) };
    assert!(!st.is_null() && error == 0);
    let set = |request: c_int, value: c_int| {
        // SAFETY: each request below takes one int.
        assert_eq!(unsafe { opus_encoder_ctl(st, request, value) }, 0, "{request} {value}");
    };
    set(4016, random.below(2) as c_int); // DTX: packets of a byte or two in silence
    let mut frames = 960;
    let mut kind = 0;
    let step = 0.004 + random.below(100) as f64 * 0.001;
    let mut at = 0usize;
    let clip = (0..len)
        .map(|i| {
            if i == 0 || random.one_in(12) {
                set(4002, [8_000, 14_000, 24_000, 48_000, 96_000, 160_000][random.below(6)]);
                set(4008, [-1000, 1101, 1102, 1103, 1104, 1105][random.below(6)]); // bandwidth
                set(4022, if channels == 2 { [-1000, 1, 2][random.below(3)] } else { -1000 });
                set(4012, random.below(2) as c_int); // in-band FEC
                set(4014, [0, 20][random.below(2)]); // loss expected
                frames = [960, 960, 960, 480, 1920, 2880, 240, 120][random.below(8)];
                kind = random.below(4);
            }
            let sound: Vec<i16> = (0..frames * channels)
                .map(|i| {
                    let t = (at + i / channels) as f64 * step * (1.0 + (i % channels) as f64 * 0.3);
                    let noise = (random.next() >> 48) as i16;
                    match kind {
                        0 => 0,
                        1 => (t.sin() * 12_000.0) as i16,
                        2 => noise / 4,
                        _ => (t.sin() * (t * 0.01).sin() * 20_000.0) as i16 + noise / 32,
                    }
                })
                .collect();
            at += frames;
            let mut packet = vec![0; 4000];
            // SAFETY: that many frames, and the packet's length.
            let n = unsafe { opus_encode(st, sound.as_ptr(), frames as c_int, packet.as_mut_ptr(), 4000) };
            assert!(n > 0, "{n}");
            packet.truncate(n as usize);
            packet
        })
        .collect();
    // SAFETY: made above, used no more.
    unsafe { opus_encoder_destroy(st) };
    clip
}

/// Sounds that begin alike, sounds that part half way, and one longer than
/// what is kept.
fn library(random: &mut Random, families: usize) -> Vec<Clip> {
    let mut all = Vec::new();
    for _ in 0..families {
        let len = 20 + random.below(100);
        let first = encoded(random, len);
        for _ in 0..random.below(4) {
            let upto = 1 + random.below(first.len() - 1);
            let len = 5 + random.below(40);
            let rest = encoded(random, len);
            all.push([&first[..upto], &rest[..]].concat());
        }
        all.push(first);
    }
    all.push(encoded(random, LONGEST as usize + 60));
    all
}

/// A stream with the item, and the decoder it is compared with.
struct Both {
    heard: Heard,
    decoder: Decoder,
    pcm: Vec<f32>,
    plain: Decoder,
    plain_pcm: Vec<f32>,
    clip: usize,
    at: usize,
}

#[derive(Default, Debug)]
struct Seen {
    packets: usize,
    served: usize,
    refused: usize,
    left: usize,
}

impl Both {
    fn new(channels: usize) -> Both {
        let make = || Decoder::new(48_000, channels).unwrap();
        Both {
            heard: Heard::new(),
            decoder: make(),
            pcm: Vec::new(),
            plain: make(),
            plain_pcm: Vec::new(),
            clip: 0,
            at: 0,
        }
    }

    fn reset(&mut self) {
        self.heard.reset();
        self.decoder.reset_state().unwrap();
        self.plain.reset_state().unwrap();
    }

    fn behind(&self) -> bool {
        matches!(self.heard.place, Place::At { caught_up: false, .. })
    }

    /// The next packet of the stream.
    fn give(&mut self, clips: &Clips, on: bool, data: &[u8], seen: &mut Seen) {
        let behind = self.behind();
        let ours = self.heard.decode(clips, on, &mut self.decoder, data, &mut self.pcm);
        let plain = decoded(&mut self.plain, data, &mut self.plain_pcm);
        match (ours, plain) {
            (Some(a), Some(b)) => assert!(same_bits(a, b), "{} and {} samples", a.len(), b.len()),
            (None, None) => seen.refused += 1,
            (a, b) => panic!("{:?} and {:?}", a.map(<[f32]>::len), b.map(<[f32]>::len)),
        }
        seen.packets += 1;
        seen.served += usize::from(self.behind());
        seen.left += usize::from(behind && !self.behind());
    }
}

/// `packets` packets to eight streams that play `library`, with all that can
/// happen to a stream.
fn play(clips: &Clips, library: &[Clip], random: &mut Random, packets: usize, switched: bool) -> Seen {
    let mut seen = Seen::default();
    let mut streams: Vec<Both> = (0..8).map(|i| Both::new(1 + i % 2)).collect();
    let mut on = true;
    for i in 0..packets {
        if switched && i % 700 == 699 {
            on = !on;
        }
        let s = random.below(streams.len());
        let s = &mut streams[s];
        let clip = &library[s.clip];
        match random.below(200) {
            // Lost, or gone past.
            0..4 => s.at += 1 + random.below(3),
            // A place gone to with no reset.
            4 => s.at = random.below(clip.len()),
            // Another sound with no reset.
            5 => (s.clip, s.at) = (random.below(library.len()), 0),
            // Another at the same place.
            6 => s.clip = random.below(library.len()),
            // A packet that is not one, or damaged.
            7 => {
                let mut bad = clip[s.at % clip.len()].clone();
                match random.below(3) {
                    0 => bad = vec![0xff, 0x00],
                    1 => {
                        let i = random.below(bad.len());
                        bad[i] ^= 1 << random.below(8);
                    }
                    _ => bad.truncate(1 + random.below(bad.len())),
                }
                s.give(clips, on, &bad, &mut seen);
            }
            // The stream given back and taken for another, with a decoder
            // that decoded something else before.
            8 => {
                let mut other = Both::new(1 + random.below(2));
                for data in library[random.below(library.len())].iter().take(3) {
                    let mut pcm = Vec::new();
                    decoded(&mut other.decoder, data, &mut pcm);
                    decoded(&mut other.plain, data, &mut pcm);
                }
                other.reset();
                other.clip = random.below(library.len());
                *s = other;
            }
            9 | 10 => {
                s.reset();
                (s.clip, s.at) = (random.below(library.len()), 0);
            }
            _ => {}
        }
        if s.at >= library[s.clip].len() {
            // The end: most sounds are followed by a reset.
            if !random.one_in(8) {
                s.reset();
            }
            (s.clip, s.at) = (random.below(library.len()), 0);
        }
        s.give(clips, on, &library[s.clip][s.at], &mut seen);
        s.at += 1;
    }
    seen
}

#[test]
fn streams_sound_as_if_each_packet_were_decoded() {
    let mut random = Random(0x1234_5678_9abc_def1);
    let library = library(&mut random, 12);
    let clips = Clips::new(BUDGET, 1 << 16);
    let seen = play(&clips, &library, &mut random, 40_000, false);
    println!("{seen:?}, {} KiB held", clips.held() >> 10);
    assert!(seen.served > seen.packets / 3 && seen.left > 300 && seen.refused > 10, "{seen:?}");
}

#[test]
fn the_switch_may_turn_at_any_packet() {
    let mut random = Random(0x9876_5432_1234_5679);
    let library = library(&mut random, 6);
    let clips = Clips::new(BUDGET, 1 << 16);
    let seen = play(&clips, &library, &mut random, 40_000, true);
    println!("{seen:?}");
    assert!(seen.served > seen.packets / 8 && seen.left > 100, "{seen:?}");
}

/// In the middle of a kept sound: turned off, the stream is on its own from
/// the next packet on; turned on again, it stays so until it is reset.
#[test]
fn a_stream_in_a_clip_when_the_switch_turns() {
    let mut random = Random(77);
    let clip = encoded(&mut random, 60);
    let clips = Clips::new(BUDGET, 1 << 16);
    let mut seen = Seen::default();
    let mut first = Both::new(2);
    clip.iter().for_each(|data| first.give(&clips, true, data, &mut seen));
    assert_eq!(seen.served, 0);
    let mut s = Both::new(2);
    clip[..29].iter().for_each(|data| s.give(&clips, true, data, &mut seen));
    assert_eq!((seen.served, s.behind()), (29, true));
    s.give(&clips, false, &clip[29], &mut seen);
    assert!(matches!(s.heard.place, Place::Alone));
    clip[30..].iter().for_each(|data| s.give(&clips, true, data, &mut seen));
    assert!(matches!(s.heard.place, Place::Alone));
    s.reset();
    clip.iter().for_each(|data| s.give(&clips, true, data, &mut seen));
    assert_eq!(seen.served, 29 + 60);
}

/// A room for a few sounds only: what is held stays within it, what no
/// stream holds is all given back, and the sound is the same.
#[test]
fn the_room_is_bounded() {
    let mut random = Random(0xabcd_ef01_2345_6789);
    let library = library(&mut random, 10);
    for budget in [0, 100 << 10, 1 << 20, 6 << 20] {
        let clips = Clips::new(budget, 1 << 14);
        let mut most = 0;
        let mut seen = Seen::default();
        for _ in 0..200 {
            let some = play(&clips, &library, &mut random, 100, false);
            seen.packets += some.packets;
            seen.served += some.served;
            most = most.max(clips.held());
        }
        let kept = clips.kept();
        let listed: usize = kept.slots.iter().filter_map(|s| s.packet.as_ref()).map(|p| p.bytes).sum();
        let live = kept.slots.iter().filter(|s| s.packet.is_some()).count();
        println!("room {budget}: {most} at most, {} now, {live} packets, {seen:?}", clips.held());
        assert!(most <= budget && listed <= clips.held());
        assert_eq!((live, live + kept.free.len()), (kept.by_link.len(), kept.slots.len()));
        // (Each from the newest to the oldest once, and back.)
        let walk = |from: u32, next: fn(&Slot) -> u32| {
            std::iter::successors((from != NONE).then_some(from), |&at| {
                Some(next(&kept.slots[at as usize])).filter(|&n| n != NONE)
            })
            .count()
        };
        assert_eq!((walk(kept.newest, |s| s.older), walk(kept.oldest, |s| s.newer)), (live, live));
        drop(kept);
        assert!(budget < 1 << 20 || seen.served > 1000, "{seen:?}");
        while clips.kept().drop_oldest() {}
        assert_eq!(clips.held(), 0);
    }
}

/// A stream keeps what brings its decoder back though all kept was dropped.
#[test]
fn a_stream_outlives_what_it_was_given() {
    let mut random = Random(5);
    let clip = encoded(&mut random, 70);
    let mut seen = Seen::default();
    for upto in [1, 2, 15, 16, 17, 31, 47, 63] {
        let clips = Clips::new(BUDGET, 1 << 14);
        let mut first = Both::new(1);
        clip.iter().for_each(|data| first.give(&clips, true, data, &mut seen));
        let mut s = Both::new(1);
        clip[..upto].iter().for_each(|data| s.give(&clips, true, data, &mut seen));
        assert!(s.behind());
        drop(first);
        while clips.kept().drop_oldest() {}
        // No more than the packets since the last state are alive.
        assert!(clips.held() < (STATE_EVERY as usize) * (MAX_FRAMES * 4 + 2048) + (64 << 10));
        clip[upto..].iter().for_each(|data| s.give(&clips, true, data, &mut seen));
        drop(s);
        while clips.kept().drop_oldest() {}
        assert_eq!(clips.held(), 0);
    }
}

/// No more than a sound's first packets are kept.
#[test]
fn a_long_sound_is_kept_to_a_length() {
    let mut random = Random(9);
    let clip = encoded(&mut random, LONGEST as usize + 40);
    let clips = Clips::new(BUDGET, 1 << 14);
    let mut seen = Seen::default();
    for _ in 0..2 {
        let mut s = Both::new(2);
        clip.iter().for_each(|data| s.give(&clips, true, data, &mut seen));
        assert!(matches!(s.heard.place, Place::Alone));
    }
    assert_eq!(seen.served, LONGEST as usize);
    assert_eq!(clips.kept().by_link.len(), LONGEST as usize);
}

/// With no room left only what was met before takes the place of the oldest.
#[test]
fn a_full_room_takes_what_is_met_again() {
    let mut random = Random(21);
    let [a, b] = [(); 2].map(|()| encoded(&mut random, 60));
    // Room for either sound, not for both: a sound larger than the room
    // pushes out its own beginning, and is never given.
    let room = [&a, &b].map(|clip| {
        let clips = Clips::new(BUDGET, 1 << 14);
        let mut s = Both::new(1);
        clip.iter().for_each(|data| s.give(&clips, true, data, &mut Seen::default()));
        clips.held()
    });
    // (Places enough that no two packets take the same one: one forgotten so
    // is not kept the second time either.)
    let clips = Clips::new(room[0].max(room[1]), 1 << 20);
    let played = |clip: &Clip| {
        let mut seen = Seen::default();
        let mut s = Both::new(1);
        clip.iter().for_each(|data| s.give(&clips, true, data, &mut seen));
        seen.served
    };
    assert_eq!((played(&a), played(&a)), (0, 60));
    // Met for the first time: it does not push the other out.
    assert_eq!((played(&b), played(&a)), (0, 60));
    // Again: it does, but for what the room had left the first time.
    assert!(played(&b) < 60);
    assert_eq!((played(&b), played(&a)), (60, 0));
}

/// Streams of four threads with one set of kept packets.
#[test]
fn threads_share_what_is_kept() {
    let mut random = Random(0x5555_aaaa_1234_4321);
    let library = library(&mut random, 8);
    // Room for all of it, and for a part.
    for (budget, one_in) in [(BUDGET, 10), (3 << 20, 20)] {
        let clips = Clips::new(budget, 1 << 16);
        std::thread::scope(|scope| {
            for thread in 1..=4u64 {
                let (clips, library) = (&clips, &library);
                scope.spawn(move || {
                    let mut random = Random(thread * 0x1357_9bdf_0246_8ace);
                    let seen = play(clips, library, &mut random, 12_000, thread == 4);
                    println!("thread {thread}: {seen:?}");
                    assert!(seen.served > seen.packets / one_in, "{seen:?}");
                });
            }
        });
        // (One packet of each thread may be over it for a moment.)
        assert!(clips.held() <= budget);
        while clips.kept().drop_oldest() {}
        assert_eq!(clips.held(), 0);
    }
}

/// Two streams of two threads that play the same new sound at the same time,
/// packet by packet: both decode or are given each one.
#[test]
fn two_streams_in_step_on_two_threads() {
    let mut random = Random(31);
    let sounds: Vec<Clip> = (0..20).map(|_| encoded(&mut random, 80)).collect();
    let clips = Clips::new(BUDGET, 1 << 16);
    let step = std::sync::Barrier::new(2);
    std::thread::scope(|scope| {
        for _ in 0..2 {
            scope.spawn(|| {
                let mut seen = Seen::default();
                let mut s = Both::new(2);
                for sound in &sounds {
                    for data in sound {
                        step.wait();
                        s.give(&clips, true, data, &mut seen);
                    }
                    s.reset();
                }
            });
        }
    });
    let packets: usize = sounds.iter().map(Vec::len).sum();
    assert_eq!(clips.kept().by_link.len(), packets);
}

/// A thread that takes denormals as zero is not given what one that does not
/// decoded, nor the other way round.
#[test]
fn threads_of_two_float_modes_share_nothing() {
    let mut random = Random(17);
    let sounds: Vec<Clip> = (0..12).map(|_| encoded(&mut random, 60)).collect();
    let clips = Clips::new(BUDGET, 1 << 16);
    let all = || {
        let mut seen = Seen::default();
        for sound in &sounds {
            let mut s = Both::new(2);
            sound.iter().for_each(|data| s.give(&clips, true, data, &mut seen));
        }
        seen.served
    };
    std::thread::scope(|scope| {
        let zeros = || {
            super::super::workers::flush_denormals();
            all()
        };
        assert_eq!(scope.spawn(zeros).join().unwrap(), 0);
        assert_eq!(scope.spawn(all).join().unwrap(), 0);
        assert_eq!(scope.spawn(zeros).join().unwrap(), 12 * 60);
        assert_eq!(scope.spawn(all).join().unwrap(), 12 * 60);
    });
}

/// The whole way of the title's commands with the item on, over the decoder
/// threads: sounds played by one stream after another, some cut short or with
/// packets left out, each output as a decoder of its own makes it.
#[test]
#[ignore = "sets the process' switch: run it alone"]
fn the_titles_commands_give_the_same_sound() {
    use super::super as apu;
    // SAFETY: no other test runs in this process.
    unsafe { std::env::set_var("CAIPI_TITLE_TASKS", "1") };
    caipi_gpu::pack::start();
    assert!(asked() && on());
    // The decoder threads run so, and it changes a sound's last bits.
    apu::workers::flush_denormals();
    const STREAMS: u32 = 16;
    let input = apu::ConnectInput {
        process: apu::DECODE_OPUS,
        streams: STREAMS,
        commands_per_stream: 2,
        memory: 0x4_0000,
        frames_per_output: 0,
        options: 0,
    };
    let mut output = apu::ConnectOutput { memory: std::ptr::null_mut(), result_event: std::ptr::null_mut() };
    let mut handle = std::ptr::null_mut();
    assert_eq!(apu::XApuConnect(&input, &mut output, &mut handle), apu::S_OK);
    // SAFETY: nothing was sent to the connection yet.
    unsafe { (*handle).asynchronous = true };
    let base = output.memory.cast::<u8>();
    let run = |command: *const apu::CommandId| {
        assert_eq!(apu::XApuEnqueueCommand(handle, command, std::ptr::null_mut()), apu::S_OK);
        let mut result = std::mem::MaybeUninit::<apu::ApuResult>::zeroed();
        while apu::XApuDequeueResult(handle, result.as_mut_ptr()) != apu::S_OK {
            std::thread::yield_now();
        }
        // SAFETY: written by the call that said so.
        unsafe { result.assume_init() }
    };
    let id = |kind, stream| apu::CommandId { kind, stream, sequence: 7, options: 0, context: 0x1234 };
    let mut random = Random(77);
    let sounds: Vec<Clip> = (0..12).map(|_| encoded(&mut random, 90)).collect();
    let mut packets = 0;
    for turn in 0..400u32 {
        let stream = turn * 7 % STREAMS;
        let sound = &sounds[random.below(sounds.len())];
        let channels = 1 + random.below(2);
        let start = apu::Activate {
            id: id(apu::ACTIVATE, stream),
            channels: channels as u32,
            init_length: 0,
            init: std::ptr::null(),
            start_pitch: 1.0,
            processing_length: 0,
            processing: std::ptr::null_mut(),
        };
        assert_eq!({ run((&raw const start).cast()).error }, apu::S_OK);
        let mut plain = Decoder::new(48_000, channels).unwrap();
        let mut pcm = Vec::new();
        for _ in 0..1 + random.below(2) {
            let until = if random.one_in(3) { random.below(90) } else { 90 };
            for data in &sound[..until] {
                if random.one_in(900) {
                    continue;
                }
                // SAFETY: a packet fits before the output's place.
                unsafe { std::ptr::copy_nonoverlapping(data.as_ptr(), base, data.len()) };
                let whole = decoded(&mut plain, data, &mut pcm).unwrap();
                let first_frame = if random.one_in(8) { random.below(200) } else { 0 };
                let frame_count = if random.one_in(8) { random.below(3000) } else { MAX_FRAMES };
                let process = apu::Process {
                    id: id(apu::PROCESS, stream),
                    pitch_ramp: 0.0,
                    target_pitch: 1.0,
                    first_frame: first_frame as u32,
                    frame_count: frame_count as u32,
                    input_length: data.len() as u32,
                    input: base,
                    output_length: (MAX_FRAMES * channels * 4) as u32,
                    output: base.wrapping_add(0x4000),
                };
                let result = run((&raw const process).cast());
                let first = first_frame.min(whole.len() / channels);
                let frames = (whole.len() / channels - first).min(frame_count);
                assert_eq!(({ result.error }, { result.frames } as usize), (apu::S_OK, frames), "turn {turn}");
                // SAFETY: that many frames were written there.
                let sound = unsafe {
                    std::slice::from_raw_parts(base.wrapping_add(0x4000).cast::<f32>(), frames * channels)
                };
                assert!(same_bits(sound, &whole[first * channels..][..frames * channels]), "turn {turn}");
                packets += 1;
            }
            assert_eq!({ run(&id(apu::RESET, stream)).error }, apu::S_OK);
            plain.reset_state().unwrap();
        }
        assert_eq!({ run(&id(apu::DEACTIVATE, stream)).error }, apu::S_OK);
    }
    assert_eq!(apu::XApuDisconnect(handle), apu::S_OK);
    let kept = clips().kept();
    let shared = kept.slots.iter().flat_map(|s| &s.packet).filter(|p| p.threads.load(Relaxed).count_ones() > 1);
    let (shared, all) = (shared.count(), kept.by_link.len());
    println!("{packets} packets, {all} kept, {shared} given to more threads than one");
    assert!(all < packets / 4 && shared > all / 4);
}

/// What each way costs a packet, with what the title plays most: 20 ms.
#[test]
#[ignore = "times"]
fn times() {
    let mut random = Random(3);
    for (channels, bitrate, application) in [(1, 32_000, 2049), (2, 96_000, 2049), (1, 16_000, 2048)] {
        let mut error = 0;
        // SAFETY: as in `encoded`.
        let st = unsafe { opus_encoder_create(48_000, channels as c_int, application, &mut error) };
        // SAFETY: the bit rate is one int.
        assert_eq!(unsafe { opus_encoder_ctl(st, 4002, bitrate as c_int) }, 0);
        let sounds: Vec<Clip> = (0..64)
            .map(|k| {
                (0..100)
                    .map(|p| {
                        let sound: Vec<i16> = (0..960 * channels)
                            .map(|i| {
                                let t = (p * 960 + i / channels) as f64 * (0.01 + k as f64 * 0.001);
                                (t.sin() * 12_000.0) as i16 + (random.next() >> 48) as i16 / 16
                            })
                            .collect();
                        let mut packet = vec![0; 1500];
                        // SAFETY: 960 frames, and the packet's length.
                        let n = unsafe { opus_encode(st, sound.as_ptr(), 960, packet.as_mut_ptr(), 1500) };
                        packet.truncate(n as usize);
                        packet
                    })
                    .collect()
            })
            .collect();
        // SAFETY: made above.
        unsafe { opus_encoder_destroy(st) };
        // Which stream's packet comes next, as sixty-four play at once.
        let packets = 6400.0;
        let mut out = vec![0f32; 960 * channels];
        let mut run = |clips: Option<(&Clips, bool)>| {
            let mut streams: Vec<(Heard, Decoder)> =
                sounds.iter().map(|_| (Heard::new(), Decoder::new(48_000, channels).unwrap())).collect();
            let mut pcm = Vec::new();
            let from = std::time::Instant::now();
            for p in 0..100 {
                for (sound, (heard, decoder)) in sounds.iter().zip(&mut streams) {
                    let sound = match clips {
                        Some((clips, on)) => heard.decode(clips, on, decoder, &sound[p], &mut pcm),
                        None => decoded(decoder, &sound[p], &mut pcm),
                    };
                    out.copy_from_slice(sound.unwrap());
                }
            }
            from.elapsed().as_nanos() as f64 / packets
        };
        let least = |mut f: Box<dyn FnMut() -> f64 + '_>| (0..7).map(|_| f()).fold(f64::MAX, f64::min);
        let plain = least(Box::new(|| run(None)));
        let off = Clips::new(BUDGET, MET);
        let off = least(Box::new(|| run(Some((&off, false)))));
        let fresh = least(Box::new(|| run(Some((&Clips::new(BUDGET, MET), true)))));
        let full = Clips::new(BUDGET, MET);
        run(Some((&full, true)));
        let served = least(Box::new(|| run(Some((&full, true)))));
        // Leaving a sound at every place of it.
        let sound = &sounds[0];
        let mut decoder = Decoder::new(48_000, channels).unwrap();
        let mut pcm = Vec::new();
        let left: Vec<f64> = (1..99)
            .map(|upto| {
                (0..7)
                    .map(|_| {
                        let mut heard = Heard::new();
                        decoder.reset_state().unwrap();
                        for data in &sound[..upto] {
                            heard.decode(&full, true, &mut decoder, data, &mut pcm);
                        }
                        let from = std::time::Instant::now();
                        heard.decode(&full, false, &mut decoder, &sound[upto], &mut pcm);
                        from.elapsed().as_nanos() as f64
                    })
                    .fold(f64::MAX, f64::min)
            })
            .collect();
        println!(
            "title {plain:.0} ns a packet ({channels} ch, {bitrate} b/s), kept: given {served:.0} ns, decoded and kept \
             {fresh:.0} ns, switch off {off:.0} ns, left half way {:.0} ns on average, {:.0} ns at most; {} KiB held \
             for {packets} packets",
            left.iter().sum::<f64>() / left.len() as f64,
            left.iter().copied().fold(0.0, f64::max),
            full.held() >> 10,
        );
    }
}
