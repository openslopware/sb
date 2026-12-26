//! PipeWire output feasibility spike (ADR-0039 open questions).
//!
//! Connects to the session PipeWire daemon, plays a 440 Hz tone through a pull-based
//! F32 stream, and prints diagnostics answering ADR-0039's open questions:
//!   1. seek/flush: `stream.flush(false)` mid-play — is queued audio retracted?
//!      (watch the `queued` column drop after [flush])
//!   2. session/headless: connects to the default remote — your running session daemon
//!   3. heard frames: `Time { ticks, delay, queued }` — heard ≈ ticks - delay - queued_frames
//!   4. defaults: requested `node.latency` vs negotiated params ([param] lines) and
//!      the delay/queued columns show the actual buffering
//!
//! Run from the spike/ directory:
//!   cargo run --bin pw_output -- --quantum 256 --rate 48000 --seconds 6 --flush-at 3
//! You should hear a 440 Hz tone (amplitude 0.2) with a brief gap at --flush-at.
//! Try different --quantum values (128, 256, 1024) to see latency change.

use std::cell::Cell;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

fn epoch_ms() -> u128 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_millis()
}

use pipewire as pw;
use pw::{properties::properties, spa};
use spa::pod::Pod;

struct Shared {
    frames_written: AtomicU64,
    phase_bits: AtomicU64,
    process_calls: AtomicU64,
    /// Tone frequency in Hz; switched at flush so a retraction of queued audio is audible.
    freq_bits: AtomicU64,
}

fn main() -> Result<(), pw::Error> {
    let mut quantum: u32 = 256;
    let mut rate: u32 = 48_000;
    let mut channels: u32 = 2;
    let mut seconds: u64 = 6;
    let mut flush_at: u64 = 3;
    let mut target: Option<u32> = None;
    let mut buffers: u32 = 0;
    let args: Vec<String> = std::env::args().collect();
    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--quantum" => { quantum = args[i + 1].parse().unwrap(); i += 2; }
            "--rate" => { rate = args[i + 1].parse().unwrap(); i += 2; }
            "--channels" => { channels = args[i + 1].parse().unwrap(); i += 2; }
            "--seconds" => { seconds = args[i + 1].parse().unwrap(); i += 2; }
            "--flush-at" => { flush_at = args[i + 1].parse().unwrap(); i += 2; }
            "--target" => { target = Some(args[i + 1].parse().unwrap()); i += 2; }
            "--buffers" => { buffers = args[i + 1].parse().unwrap(); i += 2; }
            other => {
                eprintln!("unknown argument {other:?}; usage: [--quantum N] [--rate R] [--channels C] [--seconds N] [--flush-at N] [--target NODE_ID] [--buffers N]");
                std::process::exit(2);
            }
        }
    }
    println!(
        "pw_output spike: requested node.latency={quantum}/{rate}, rate={rate}, channels={channels}, seconds={seconds}, flush-at={flush_at}s, target={target:?}, buffers={buffers}"
    );
    println!("connecting to the default PipeWire remote (your session daemon)...");

    pw::init();
    let mainloop = pw::main_loop::MainLoopRc::new(None)?;
    let context = pw::context::ContextRc::new(&mainloop, None)?;
    let core = context.connect_rc(None)?;
    // The stream borrows the core and is moved into a 'static timer closure; PipeWire
    // objects live until process exit anyway, so leaking the core handle is fine here.
    let core: &'static pw::core::CoreRc = Box::leak(Box::new(core));
    println!("connected to the session daemon.");

    let shared = Arc::new(Shared {
        frames_written: AtomicU64::new(0),
        phase_bits: AtomicU64::new(0),
        process_calls: AtomicU64::new(0),
        freq_bits: AtomicU64::new(440f64.to_bits()),
    });

    let stream = pw::stream::StreamBox::new(
        core,
        "sb-pw-spike",
        properties! {
            *pw::keys::MEDIA_TYPE => "Audio",
            *pw::keys::MEDIA_ROLE => "Music",
            *pw::keys::MEDIA_CATEGORY => "Playback",
            *pw::keys::AUDIO_CHANNELS => channels.to_string(),
            *pw::keys::NODE_NAME => "sb-pw-spike",
            *pw::keys::NODE_LATENCY => format!("{quantum}/{rate}"),
        },
    )?;

    let shared_cb = shared.clone();
    let _listener = stream
        .add_local_listener_with_user_data(shared_cb)
        .state_changed(|_, _, old, new| {
            eprintln!("[state] {old:?} -> {new:?}");
        })
        .param_changed(|_, _, id, param| {
            match param {
                Some(p) => eprintln!("[param] id={id} bytes={}", p.as_bytes().len()),
                None => eprintln!("[param] id={id} cleared"),
            }
        })
        .process(move |stream, shared: &mut Arc<Shared>| {
            shared.process_calls.fetch_add(1, Ordering::Relaxed);
            let Some(mut buffer) = stream.dequeue_buffer() else {
                return; // underrun: no buffer available this cycle
            };
            let datas = buffer.datas_mut();
            let stride = 4 * channels as usize; // F32 interleaved
            let data = &mut datas[0];
            let n_frames = if let Some(slice) = data.data() {
                let n = slice.len() / stride;
                let mut phase = f64::from_bits(shared.phase_bits.load(Ordering::Relaxed));
                let freq = f64::from_bits(shared.freq_bits.load(Ordering::Relaxed));
                for i in 0..n {
                    phase += 2.0 * std::f64::consts::PI * freq / rate as f64;
                    if phase >= 2.0 * std::f64::consts::PI {
                        phase -= 2.0 * std::f64::consts::PI;
                    }
                    let val = (phase.sin() * 0.2) as f32;
                    for c in 0..channels as usize {
                        let start = (i * channels as usize + c) * 4;
                        slice[start..start + 4].copy_from_slice(&val.to_le_bytes());
                    }
                }
                shared.phase_bits.store(phase.to_bits(), Ordering::Relaxed);
                shared.frames_written.fetch_add(n as u64, Ordering::Relaxed);
                n
            } else {
                0
            };
            let chunk = data.chunk_mut();
            *chunk.offset_mut() = 0;
            *chunk.stride_mut() = stride as i32;
            *chunk.size_mut() = (stride * n_frames) as u32;
        })
        .register()?;

    // Format param: F32 interleaved at the requested rate/channels.
    let mut audio_info = spa::param::audio::AudioInfoRaw::new();
    audio_info.set_format(spa::param::audio::AudioFormat::F32LE);
    audio_info.set_rate(rate);
    audio_info.set_channels(channels);
    let mut position = [0; spa::param::audio::MAX_CHANNELS];
    if channels >= 1 {
        position[0] = spa_sys::SPA_AUDIO_CHANNEL_FL;
    }
    if channels >= 2 {
        position[1] = spa_sys::SPA_AUDIO_CHANNEL_FR;
    }
    audio_info.set_position(position);

    let values: Vec<u8> = pw::spa::pod::serialize::PodSerializer::serialize(
        std::io::Cursor::new(Vec::new()),
        &pw::spa::pod::Value::Object(pw::spa::pod::Object {
            type_: spa_sys::SPA_TYPE_OBJECT_Format,
            id: spa_sys::SPA_PARAM_EnumFormat,
            properties: audio_info.into(),
        }),
    )
    .unwrap()
    .0
    .into_inner();

    let mut pod_store: Vec<Vec<u8>> = vec![values];
    if buffers > 0 {
        // Request small buffers: `buffers` blocks of one quantum each. This is the lever
        // that actually bounds latency — the quantum alone left us 48 quanta ahead.
        let stride = 4 * channels as i32;
        let size = (quantum * channels * 4) as i32;
        let obj = pw::spa::pod::Object {
            type_: spa_sys::SPA_TYPE_OBJECT_ParamBuffers,
            id: spa_sys::SPA_PARAM_Buffers,
            properties: vec![
                pw::spa::pod::Property {
                    key: spa_sys::SPA_PARAM_BUFFERS_blocks,
                    flags: pw::spa::pod::PropertyFlags::empty(),
                    value: pw::spa::pod::Value::Int(buffers as i32),
                },
                pw::spa::pod::Property {
                    key: spa_sys::SPA_PARAM_BUFFERS_size,
                    flags: pw::spa::pod::PropertyFlags::empty(),
                    value: pw::spa::pod::Value::Int(size),
                },
                pw::spa::pod::Property {
                    key: spa_sys::SPA_PARAM_BUFFERS_stride,
                    flags: pw::spa::pod::PropertyFlags::empty(),
                    value: pw::spa::pod::Value::Int(stride),
                },
            ],
        };
        let bytes = pw::spa::pod::serialize::PodSerializer::serialize(
            std::io::Cursor::new(Vec::new()),
            &pw::spa::pod::Value::Object(obj),
        )
        .unwrap()
        .0
        .into_inner();
        pod_store.push(bytes);
        println!("requesting {buffers} buffers of {size} bytes (one quantum each, stride {stride})");
    }
    // Pods are borrowed views over pod_store; connect copies them, so both can drop after.
    let mut params: Vec<&Pod> = pod_store.iter().map(|b| Pod::from_bytes(b).unwrap()).collect();
    stream.connect(
        spa::utils::Direction::Output,
        target,
        pw::stream::StreamFlags::AUTOCONNECT
            | pw::stream::StreamFlags::MAP_BUFFERS
            | pw::stream::StreamFlags::RT_PROCESS,
        &mut params,
    )?;
    println!("stream connected (AUTOCONNECT|MAP_BUFFERS|RT_PROCESS); waiting for state Running...");

    // Everything below runs on the mainloop thread via a timer: no cross-thread access.
    let stream = Rc::new(stream);
    let flushed = Cell::new(false);
    let start = Instant::now();
    let ml = mainloop.clone();
    let stream_t = stream.clone();
    let shared_t = shared.clone();
    let timer = mainloop.loop_().add_timer(move |_expirations| {
        let el = start.elapsed();
        let el_s = el.as_secs_f64();
        match stream_t.time() {
            Ok(t) => {
                let frac = t.rate();
                let tick_hz = frac.denom as f64 / frac.num.max(1) as f64;
                let now_s = t.now() as f64 / 1e9;
                let ticks = t.ticks();
                let delay = t.delay();
                let queued_bytes = t.queued();
                let queued_frames = queued_bytes / (4 * channels as u64);
                let heard = ticks as i64 - delay - queued_frames as i64;
                let written = shared_t.frames_written.load(Ordering::Relaxed);
                let ahead = written as i64 - ticks as i64;
                println!(
                    "[t={el_s:4.1}s] state={:?} node={} now={now_s:8.3}s ticks={ticks:>8} ({:.2}s) delay={delay:>5}fr queued={queued_bytes:>7}B/{queued_frames:>5}fr heard~{heard:>8}fr written={written:>8}fr ahead={ahead:>6}fr calls={}",
                    stream_t.state(),
                    stream_t.node_id(),
                    ticks as f64 / tick_hz,
                    shared_t.process_calls.load(Ordering::Relaxed),
                );
            }
            Err(e) => println!("[t={el_s:4.1}s] time() error: {e}"),
        }
        if !flushed.get() && el_s >= flush_at as f64 {
            flushed.set(true);
            println!("[flush] epoch_ms={}", epoch_ms());
            if let Ok(t) = stream_t.time() {
                println!(
                    "[flush] before: queued={}B delay={}fr ticks={}",
                    t.queued(),
                    t.delay(),
                    t.ticks()
                );
            }
            match stream_t.flush(false) {
                Ok(()) => {
                    // Switch the tone pitch: if queued audio was retracted you hear the new
                    // pitch immediately; if it plays out first, the change comes late.
                    shared_t.freq_bits.store(880f64.to_bits(), Ordering::Relaxed);
                    println!("[flush] stream.flush(drain=false) Ok; tone switched 440->880 Hz — listen for WHEN the pitch changes");
                }
                Err(e) => println!("[flush] stream.flush(false) ERROR: {e}"),
            }
            if let Ok(t) = stream_t.time() {
                println!(
                    "[flush] immediately after: queued={}B delay={}fr ticks={}",
                    t.queued(),
                    t.delay(),
                    t.ticks()
                );
            }
        }
        if el_s >= seconds as f64 {
            println!(
                "[done] total frames written={} process_calls={}",
                shared_t.frames_written.load(Ordering::Relaxed),
                shared_t.process_calls.load(Ordering::Relaxed)
            );
            ml.quit();
        }
    });
    timer.update_timer(
        Some(Duration::from_millis(500)),
        Some(Duration::from_millis(500)),
    );

    println!("running mainloop for {seconds}s (tone audible on your default output)... epoch_ms={}", epoch_ms());
    mainloop.run();
    println!("mainloop exited.");
    Ok(())
}
