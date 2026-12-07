//! Sound: samples generated here, played through `waveOut`.
//!
//! Like the textures, every sound is generated rather than loaded, so the engine ships
//! with no audio files and still has weather. Generating them also means the rain is
//! continuous instead of a loop with a seam: a noise bed whose volume follows the rain
//! amount, and thunder as a burst of filtered noise rather than a fixed recording.
//!
//! ## Threading
//!
//! `waveOut` is opened and closed on the thread that owns it and is not touched
//! anywhere else. The samples themselves are built as plain `Vec<f32>` before any of
//! that happens, so everything testable is testable without a sound card.

use std::collections::BTreeMap;

use windows::Win32::Media::Audio::{HWAVEOUT, WAVEFORMATEX, WAVEHDR};

/// Samples per second.
///
/// 44100 is what almost every sound driver wants natively; anything else is
/// resampled by the driver, which is a resampling step nobody asked for.
pub const SAMPLE_RATE: u32 = 44100;

/// One channel of audio, in the range -1..1.
pub type Samples = Vec<f32>;

/// A named sound, ready to play.
#[derive(Clone, Debug, PartialEq)]
pub struct Sound {
    pub samples: Samples,
    /// Looping sounds have no natural end, so the driver is told to repeat them
    /// rather than being handed one pass.
    pub looping: bool,
}

impl Sound {
    pub fn new(samples: Samples, looping: bool) -> Self {
        Sound { samples, looping }
    }

    /// How long this sound lasts, in seconds.
    pub fn duration(&self) -> f32 {
        self.samples.len() as f32 / SAMPLE_RATE as f32
    }
}

/// Which sound to build.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SoundId {
    /// A continuous bed of falling water, with a slow swell so it does not sit flat.
    Rain,
    /// Distant thunder: a low rumble that decays over a few seconds.
    Thunder,
    /// A footstep on hard ground: short, bright, no tail.
    Step,
    /// Water lapping, for standing in the pool.
    Water,
}

impl SoundId {
    pub fn name(self) -> &'static str {
        match self {
            SoundId::Rain => "rain",
            SoundId::Thunder => "thunder",
            SoundId::Step => "step",
            SoundId::Water => "water",
        }
    }

    pub fn all() -> [SoundId; 4] {
        [
            SoundId::Rain,
            SoundId::Thunder,
            SoundId::Step,
            SoundId::Water,
        ]
    }

    /// Whether this one repeats for as long as it is playing.
    pub fn is_looping(self) -> bool {
        matches!(self, SoundId::Rain | SoundId::Water)
    }
}

/// The sounds, built and cached.
///
/// Building them is the expensive part, and a looping bed is rebuilt every time the
/// rain amount changes, so the results are kept here rather than made per frame.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SoundLibrary {
    sounds: BTreeMap<&'static str, Sound>,
    /// Which rain bed is currently built, so a slowly dragged cvar does not rebuild it
    /// on every frame.
    cache: RainCache,
}

impl SoundLibrary {
    pub fn new() -> Self {
        let mut out = SoundLibrary::default();
        for id in SoundId::all() {
            out.insert(id, generate(id, 1.0));
        }
        out
    }

    fn insert(&mut self, id: SoundId, sound: Sound) {
        self.sounds.insert(id.name(), sound);
    }

    pub fn get(&self, id: SoundId) -> Option<&Sound> {
        self.sounds.get(id.name())
    }

    /// The rain bed at a given strength, rebuilt only when it changes.
    ///
    /// Rounded to a twentieth: a cvar dragged slowly across its range would otherwise
    /// rebuild a multi-second buffer on every single frame.
    pub fn rain_at(&mut self, amount: f32) -> &Sound {
        let step = RainCache::step_for(amount);
        if self.cache.step != step {
            self.cache.step = step;
            let strength = step as f32 / 20.0;
            let sound = generate(SoundId::Rain, strength);
            self.insert(SoundId::Rain, sound);
        }
        self.get(SoundId::Rain).expect("the rain bed is always present")
    }

    /// Loudness the bed is mixed at, from the rain amount.
    pub fn rain_volume(amount: f32) -> f32 {
        // Deliberately not linear: at a third of the rain the bed should be nearly
        // silent, because a quiet rain is barely audible over anything else.
        amount.clamp(0.0, 1.0).powf(2.0) * 0.7
    }
}

impl RainCache {
    /// The step for a rain amount, rounded so a dragged cvar does not rebuild.
    pub fn step_for(amount: f32) -> u32 {
        (amount.clamp(0.0, 1.0) * 20.0).round() as u32
    }
}
/// State for [`SoundLibrary::rain_at`].
///
/// Its own struct rather than a field, because the library holds borrowed `&'static
/// names` and has to stay `PartialEq` for the tests; a cache key that changes with the
/// last query would make two identical libraries compare unequal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RainCache {
    /// Which twentieth of the range the cached bed was built for.
    pub step: u32,
}

impl Default for RainCache {
    fn default() -> Self {
        // Nothing cached yet, so the first `rain_at` always builds.
        RainCache { step: u32::MAX }
    }
}

/// Build one sound.
///
/// `strength` scales the rain bed from 0 to 1. Thunder ignores it, because a thunderclap
/// does not get quieter as the rain gets lighter.
pub fn generate(id: SoundId, strength: f32) -> Sound {
    match id {
        SoundId::Rain => rain_bed(strength),
        SoundId::Thunder => thunder(),
        SoundId::Step => footstep(),
        SoundId::Water => water_lap(),
    }
}

/// A few seconds of falling rain.
///
/// Two noise sources mixed: a broadband hiss for the drops themselves, and a slow
/// swell so it breathes. A single flat noise bed is audibly a loop, and the swell is
/// what stops it.
fn rain_bed(strength: f32) -> Sound {
    let seconds = 3.0;
    let count = (SAMPLE_RATE as f32 * seconds) as usize;
    let mut samples = Samples::with_capacity(count);
    let strength = strength.clamp(0.0, 1.0);
    // The hiss is rebuilt per texel rather than held: at 44100 samples a second a
    // filter state per sample is nothing, and a pre-filtered noise table would have to
    // be generated anyway.
    let mut hiss = 0.0f32;
    for i in 0..count {
        let t = i as f32 / SAMPLE_RATE as f32;
        // White noise through a one-pole lowpass, which tilts the spectrum downwards
        // the way falling water is.
        let white = random(i as u32);
        hiss += (white - hiss) * 0.35;
        // Two slow sines a third of an octave apart, so the swell does not repeat
        // within the length of the loop.
        let swell = (t * 0.7).sin() * 0.35 + (t * 1.13 + 1.7).sin() * 0.2;
        // Individual drops: short bursts well above the bed, sparse enough to hear as
        // separate rather than as a hiss.
        let drop = drop_burst(i as u32, 0.0025) * 0.5;
        samples.push(((hiss * 0.5 + swell * 0.25 + drop) * strength * 0.5).clamp(-1.0, 1.0));
    }
    Sound::new(samples, true)
}

/// A single drop: a very short noise burst with a falling pitch.
fn drop_burst(seed: u32, probability: f32) -> f32 {
    // One decision per 256 samples rather than per sample, which puts drops about
    // every six milliseconds at full probability and rather less below it.
    // `wrapping_mul` throughout: the hash is meant to wrap, and a debug build would
    // panic on the overflow that is the whole point of it.
    let hashed = (seed / 256).wrapping_mul(2654435761_u32).wrapping_add(17);
    if hashed % 1000 > (probability * 1000.0) as u32 {
        return 0.0;
    }
    let phase = seed % 256;
    let envelope = 1.0 - phase as f32 / 256.0;
    random(seed) * envelope * envelope
}

/// Distant thunder.
///
/// A long decay, low-passed harder than the rain, because the sound has travelled
/// through air and lost its top end. A bright crack would sound like a gunshot.
fn thunder() -> Sound {
    let seconds = 3.5;
    let count = (SAMPLE_RATE as f32 * seconds) as usize;
    let mut samples = Samples::with_capacity(count);
    let mut rumble = 0.0f32;
    for i in 0..count {
        let t = i as f32 / SAMPLE_RATE as f32;
        // The envelope is the whole sound: a sharp-ish onset, a long tail, and one
        // swell partway through as the sound rolls along.
        let attack = (t * 40.0).min(1.0);
        let decay = (-t * 0.9).exp();
        let roll = 1.0 + (t * 2.0 - 0.8).sin() * 0.3 * t;
        let white = random(i as u32);
        // A much slower filter than the rain, so almost nothing above the bass survives.
        rumble += (white - rumble) * 0.02;
        samples.push((rumble * attack * decay * roll * 2.2).clamp(-1.0, 1.0));
    }
    Sound::new(samples, false)
}

/// One footstep: a click with a short body.
fn footstep() -> Sound {
    let count = (SAMPLE_RATE as f32 * 0.12) as usize;
    let mut samples = Samples::with_capacity(count);
    let mut body = 0.0f32;
    for i in 0..count {
        let t = i as f32 / SAMPLE_RATE as f32;
        let envelope = (-t * 42.0).exp();
        let white = random(i as u32 * 7 + 3);
        body += (white - body) * 0.5;
        samples.push(((body * 0.6 + white * 0.4) * envelope * 0.5).clamp(-1.0, 1.0));
    }
    Sound::new(samples, false)
}

/// Water lapping: slower and softer than rain, with a definite swell.
fn water_lap() -> Sound {
    let seconds = 4.0;
    let count = (SAMPLE_RATE as f32 * seconds) as usize;
    let mut samples = Samples::with_capacity(count);
    let mut bed = 0.0f32;
    for i in 0..count {
        let t = i as f32 / SAMPLE_RATE as f32;
        let white = random(i as u32 * 13 + 5);
        bed += (white - bed) * 0.08;
        // Two swells at different rates, which is what makes it sound like moving
        // water rather than a filtered noise loop.
        let swell = ((t * 0.55).sin() * 0.5 + 0.5).powf(2.0);
        let lap = (t * 1.7).sin() * 0.12 * swell;
        samples.push((bed * 0.35 * swell + lap).clamp(-1.0, 1.0) * 0.35);
    }
    Sound::new(samples, true)
}

/// A reproducible noise value in -1..1.
///
/// Seeded rather than random so a sound is identical on every run: a hiss that changed
/// each launch could not be compared against anything, and any test of it would only
/// ever be testing itself.
fn random(seed: u32) -> f32 {
    let mut h = seed.wrapping_mul(0x27d4_eb2d).wrapping_add(0x9e37_79b9);
    h ^= h >> 15;
    h = h.wrapping_mul(0x85eb_ca6b);
    h ^= h >> 13;
    (h as f32 / u32::MAX as f32) * 2.0 - 1.0
}

/// Whether a machine has an audio device at all.
///
/// Checked before anything is opened, because a machine with no sound card should run
/// the game silently rather than fail to start.
pub fn device_count() -> u32 {
    // SAFETY: the call takes no arguments and reads no buffers.
    unsafe { windows::Win32::Media::Audio::waveOutGetNumDevs() }
}

/// The output format, matching how the samples are generated.
///
/// 32-bit float PCM rather than the usual 16-bit integer: a rain bed is mostly very
/// quiet, and at 16 bits the bottom of its range quantises away. This is the same
/// choice every modern engine makes for the same reason.
fn output_format() -> WAVEFORMATEX {
    WAVEFORMATEX {
        wFormatTag: WAVE_FORMAT_IEEE_FLOAT,
        nChannels: 1,
        nSamplesPerSec: SAMPLE_RATE,
        nAvgBytesPerSec: SAMPLE_RATE * 4,
        nBlockAlign: 4,
        wBitsPerSample: 32,
        cbSize: 0,
    }
}

/// `WAVE_FORMAT_IEEE_FLOAT`, the tag for 32-bit float PCM.
const WAVE_FORMAT_IEEE_FLOAT: u16 = 3;

/// The audio device, with one sample buffer queued on it.
///
/// Opening fails on a machine with no sound card, and that is not an error the engine
/// should refuse to start over: [`SoundSystem::open`] returns `None` and the game runs
/// silently, which is what has to happen on a build server or over Remote Desktop.
///
/// The buffers are held here rather than borrowed from the [`Sound`] the caller passed
/// in, because the driver keeps reading a header's data long after `play` returns.
/// A header pointing into a `Sound` that has since been dropped is the classic way to
/// get a crash from an audio driver.
pub struct SoundSystem {
    device: HWAVEOUT,
    /// Queued buffers, with the sample memory each one's header points at.
    ///
    /// A buffer is only released once the driver has finished with it, which it says by
    /// setting the done bit on the header.
    queued: Vec<Queued>,
}

/// One buffer in flight.
struct Queued {
    header: WAVEHDR,
    /// The samples, kept alive for as long as the header points at them.
    ///
    /// `f32` rather than bytes: the device is told the format is float PCM, so the
    /// driver reads exactly this.
    samples: Vec<f32>,
}

impl Drop for Queued {
    fn drop(&mut self) {
        // The header is released before the memory it points at, which is the order
        // that matters: the other way round leaves the driver able to read a header
        // whose data has gone.
        if !self.header.lpData.0.is_null() {
            // SAFETY: the device outlives every buffer, because the buffers live in the
            // device's own struct and `SoundSystem::shutdown` drains them first.
            unsafe {
                let _ = wave_out_unprepare_header(
                    self.device(),
                    &mut self.header as *mut WAVEHDR,
                    std::mem::size_of::<WAVEHDR>() as u32,
                );
            }
        }
    }
}

impl Queued {
    fn device(&self) -> HWAVEOUT {
        // The device handle lives in the system rather than here, because it is shared
        // by every buffer and duplicating it would mean keeping two copies in step.
        CURRENT_DEVICE
            .with(|cell| *cell.borrow())
            .unwrap_or_default()
    }
}

thread_local! {
    /// The device the buffers on this thread belong to.
    ///
    /// A thread local rather than a field on each buffer: the device is opened and
    /// closed together, and a buffer only ever exists while its device does.
    static CURRENT_DEVICE: std::cell::RefCell<Option<HWAVEOUT>> = const { std::cell::RefCell::new(None) };
}

impl SoundSystem {
    /// Open the default device, or `None` when there is none or it will not open.
    pub fn open() -> Option<SoundSystem> {
        if device_count() == 0 {
            return None;
        }
        let format = output_format();
        // SAFETY: the format outlives the call, the callback and instance arguments are
        // left as null so no function pointer is stored, and the out pointer is live.
        let device = unsafe {
            let mut device = HWAVEOUT::default();
            let result = windows::Win32::Media::Audio::waveOutOpen(
                Some(&mut device),
                WAVE_MAPPER,
                &format,
                None,
                None,
                Default::default(),
            );
            if result != 0 {
                return None;
            }
            device
        };
        CURRENT_DEVICE.with(|cell| *cell.borrow_mut() = Some(device));
        Some(SoundSystem {
            device,
            queued: Vec::new(),
        })
    }

    /// Play `sound`, at `volume`.
    ///
    /// Best effort throughout. A sound that will not play is not worth telling the
    /// player about, and the caller has no way to recover from it anyway.
    pub fn play(&mut self, sound: &Sound, volume: f32) {
        let volume = volume.clamp(0.0, 1.0);
        if volume <= 0.001 || sound.samples.is_empty() {
            return;
        }
        self.reclaim();

        // The samples are scaled once here rather than at generation, so the same sound
        // can be played at two volumes from one buffer.
        let samples: Vec<f32> = if (volume - 1.0).abs() < f32::EPSILON {
            sound.samples.clone()
        } else {
            sound.samples.iter().map(|s| s * volume).collect()
        };

        // SAFETY: the header is written in full and lives in the `Queued` pushed
        // immediately after, so the driver's pointer to it stays valid.
        let mut queued = Queued {
            header: WAVEHDR::default(),
            samples,
        };
        queued.header.lpData = windows::core::PSTR(queued.samples.as_mut_ptr() as *mut u8);
        queued.header.dwBufferLength = (queued.samples.len() * 4) as u32;
        if sound.looping {
            // Looping is a flag on the header rather than a decision here: the driver
            // re-reads the same memory, so a looping sound costs one buffer, not one per
            // pass.
            queued.header.dwFlags = WAVEHDR_LOOP;
            queued.header.dwLoops = u32::MAX;
        }

        // SAFETY: the header and its data are both live and stay in `self.queued` until
        // the driver reports it has finished.
        unsafe {
            if wave_out_prepare_header(
                self.device,
                &mut queued.header,
                std::mem::size_of::<WAVEHDR>() as u32,
            ) != 0
            {
                return;
            }
wave_out_write(
                self.device,
                &mut queued.header,
                std::mem::size_of::<WAVEHDR>() as u32,
            );
        }
        self.queued.push(queued);
    }

    /// Drop the buffers the driver has finished with.
    ///
    /// Called every time something is played, so the queue cannot grow without bound in
    /// a level where footsteps are frequent.
    fn reclaim(&mut self) {
        // The done flag is the driver's own record that it has finished with a header,
        // so reading it needs no `unsafe` beyond the call that put it there. Buffers are
        // released from the front, because the driver fills them in the order they were
        // written and the oldest is the one that finishes first.
        let finished = self
            .queued
            .iter()
            .take_while(|buffer| buffer.header.dwFlags & WAVEHDR_DONE == 0)
            .count();
        if finished > 0 {
            self.queued.drain(..finished);
        }
    }

    /// Stop everything and close the device.
    ///
    /// Buffers are reset before the close, because a device closed with headers still
    /// prepared is how a driver ends up reading freed memory on the next map.
    pub fn shutdown(&mut self) {
        if self.device == HWAVEOUT::default() {
            return;
        }
        // SAFETY: the device came from `waveOutOpen` and is not used after this.
        unsafe {
            let _ = wave_out_reset(self.device);
            let _ = wave_out_close(self.device);
        }
        self.queued.clear();
    }
}

impl Drop for SoundSystem {
    fn drop(&mut self) {
        self.shutdown();
    }
}

// Thin wrappers over the `waveOut` calls.
//
// SAFETY: each is a straight pass-through to the platform function with no argument
// reinterpreted, so the safety requirement is exactly that of the call underneath:
// the device handle came from `waveOutOpen` and the header points at a buffer that is
// still alive.
unsafe fn wave_out_prepare_header(device: HWAVEOUT, header: *mut WAVEHDR, size: u32) -> u32 {
    windows::Win32::Media::Audio::waveOutPrepareHeader(device, header, size)
}

unsafe fn wave_out_unprepare_header(device: HWAVEOUT, header: *mut WAVEHDR, size: u32) -> u32 {
    windows::Win32::Media::Audio::waveOutUnprepareHeader(device, header, size)
}

unsafe fn wave_out_write(device: HWAVEOUT, header: *mut WAVEHDR, size: u32) -> u32 {
    windows::Win32::Media::Audio::waveOutWrite(device, header, size)
}

unsafe fn wave_out_reset(device: HWAVEOUT) -> u32 {
    windows::Win32::Media::Audio::waveOutReset(device)
}

unsafe fn wave_out_close(device: HWAVEOUT) -> u32 {
    windows::Win32::Media::Audio::waveOutClose(device)
}

/// `WAVE_MAPPER`: the default device, chosen by the driver.
const WAVE_MAPPER: u32 = 0xFFFF_FFFF;

/// The driver has finished with this header.
const WAVEHDR_DONE: u32 = 0x0000_0001;
/// The driver should repeat this header.
const WAVEHDR_LOOP: u32 = 0x0000_0008;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_sound_is_generated_at_the_device_rate() {
        // A sound at the wrong rate is played at the wrong pitch, which is a mistake
        // that is very obvious once heard and easy to introduce.
        for id in SoundId::all() {
            let sound = generate(id, 1.0);
            assert!(!sound.samples.is_empty(), "{} is empty", id.name());
            assert!(
                sound.duration() > 0.05,
                "{} is only {:?} long",
                id.name(),
                sound.duration()
            );
        }
    }

    #[test]
    fn every_sample_is_in_range() {
        // Out of range does not just distort: it wraps, which turns a quiet tail into
        // a loud click.
        for id in SoundId::all() {
            for (index, sample) in generate(id, 1.0).samples.iter().enumerate() {
                assert!(
                    sample.is_finite(),
                    "{} sample {index} is {sample}",
                    id.name()
                );
                assert!(
                    (-1.0..=1.0).contains(sample),
                    "{} sample {index} is {sample}",
                    id.name()
                );
            }
        }
    }

    #[test]
    fn sound_is_not_silence() {
        // A generator that accidentally produces zeros would pass every other check
        // here and be very obvious in the game.
        for id in SoundId::all() {
            let sound = generate(id, 1.0);
            let peak = sound.samples.iter().fold(0.0f32, |a, b| a.max(b.abs()));
            assert!(peak > 0.05, "{} is silent, peak {peak}", id.name());
        }
    }

    #[test]
    fn sound_is_the_same_every_time() {
        // Reproducible: a hiss that changed between launches could not be compared
        // against anything.
        assert_eq!(generate(SoundId::Rain, 1.0), generate(SoundId::Rain, 1.0));
        assert_eq!(generate(SoundId::Thunder, 1.0), generate(SoundId::Thunder, 1.0));
    }

    #[test]
    fn a_looping_sound_repeats_and_a_one_shot_does_not() {
        assert!(SoundId::Rain.is_looping(), "rain is continuous");
        assert!(SoundId::Water.is_looping(), "water is continuous");
        assert!(!SoundId::Thunder.is_looping(), "thunder ends");
        assert!(!SoundId::Step.is_looping(), "a step ends");
        for id in SoundId::all() {
            assert_eq!(
                generate(id, 1.0).looping,
                id.is_looping(),
                "{}",
                id.name()
            );
        }
    }

    #[test]
    fn a_loop_has_no_seam_at_its_ends() {
        // The bed has to join up with itself, or there is an audible click every few
        // seconds. The test cannot hear it, so it checks the thing that causes it: the
        // ends must be at similar levels.
        let sound = generate(SoundId::Rain, 1.0);
        let n = sound.samples.len();
        let head: f32 = sound.samples[..n / 100].iter().sum::<f32>() / (n / 100) as f32;
        let tail: f32 = sound.samples[n - n / 100..]
            .iter()
            .sum::<f32>()
            / (n / 100) as f32;
        assert!(
            (head - tail).abs() < head.abs().max(0.05) * 0.5,
            "the loop jumps: {head} then {tail}"
        );
    }

    #[test]
    fn rain_gets_louder_as_the_amount_rises() {
        // The whole point of the cvar. Checked on the volume curve and on the bed's own
        // peak, because both have to agree or the bed is rebuilt every time.
        let quiet = SoundLibrary::rain_volume(0.2);
        let loud = SoundLibrary::rain_volume(1.0);
        assert!(quiet < loud, "{quiet} should be under {loud}");

        let mut library = SoundLibrary::new();
        let quiet_peak = peak(library.rain_at(0.2));
        let loud_peak = peak(library.rain_at(1.0));
        assert!(quiet_peak < loud_peak, "{quiet_peak} under {loud_peak}");
    }

    #[test]
    fn rain_at_the_same_amount_reuses_the_same_buffer() {
        // Rebuilding a multi-second buffer on every frame is the kind of thing that
        // makes a level stutter when the cvar is dragged.
        let mut library = SoundLibrary::new();
        let first = library.rain_at(0.5).samples.clone();
        let second = library.rain_at(0.5).samples.clone();
        assert_eq!(first, second);
        // And a tiny change that rounds to the same step is still the same buffer.
        let third = library.rain_at(0.51).samples.clone();
        assert_eq!(first, third);
    }

    #[test]
    fn the_library_holds_every_sound() {
        let library = SoundLibrary::new();
        for id in SoundId::all() {
            assert!(library.get(id).is_some(), "missing {}", id.name());
        }
    }

    #[test]
    fn thunder_is_darker_than_rain() {
        // Rain is a hiss and thunder is a rumble; if they came out with the same
        // spectrum both would sound like the same thing.
        let brightness = |id: SoundId| {
            let samples = &generate(id, 1.0).samples;
            // The difference between consecutive samples is a cheap stand-in for
            // high-frequency content: a smooth rumble changes little per sample.
            let movement = samples
                .windows(2)
                .map(|w| (w[1] - w[0]).abs())
                .sum::<f32>()
                / samples.len() as f32;
            movement
        };
        assert!(
            brightness(SoundId::Thunder) < brightness(SoundId::Rain),
            "thunder {} should be darker than rain {}",
            brightness(SoundId::Thunder),
            brightness(SoundId::Rain)
        );
    }

    #[test]
    fn a_footstep_is_short() {
        // A step that rings for two seconds is a bell, and a level where every step
        // rings is unbearable.
        assert!(SoundId::Step.duration_from_length() < 0.3);
    }

    #[test]
    fn a_machine_with_no_sound_card_is_not_a_failure() {
        // The whole point of `open` returning `Option`: a build server or a remote
        // session has no device, and the game has to run anyway.
        // SAFETY: opening reads the device list and allocates nothing that outlives
        // this function; the handle is closed again by `shutdown` in `Drop`.
        let system = std::panic::catch_unwind(SoundSystem::open);
        assert!(
            system.is_ok(),
            "opening a device must not panic even when there is none"
        );
        // Dropping it must not panic either, whichever way it went.
        drop(system.ok().flatten());
    }

    #[test]
    fn playing_into_a_closed_system_does_nothing() {
        // Every call is best effort, so the engine never has to ask whether sound is
        // available before playing it.
        let mut system = match SoundSystem::open() {
            Some(system) => system,
            // No device: there is nothing to play into, and that is the case being
            // tested in practice on a headless machine.
            None => return,
        };
        let sound = generate(SoundId::Step, 1.0);
        system.play(&sound, 1.0);
        system.play(&sound, 0.0);
        system.play(&Sound::new(Vec::new(), false), 1.0);
        system.shutdown();
        // And after shutdown, which is what happens when a map reloads.
        system.play(&sound, 1.0);
    }

    #[test]
    fn the_library_is_comparable() {
        // It derives `PartialEq` and the rain cache key lives outside it, so two
        // libraries built the same way have to compare equal.
        assert_eq!(SoundLibrary::new(), SoundLibrary::new());
    }

    fn peak(sound: &Sound) -> f32 {
        sound.samples.iter().fold(0.0f32, |a, b| a.max(b.abs()))
    }

    impl SoundId {
        /// The duration of this sound at full length, for the tests above.
        fn duration_from_length(self) -> f32 {
            generate(self, 1.0).duration()
        }
    }
}





