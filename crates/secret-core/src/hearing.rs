//! Finds speech in what a microphone picks up, by how loud it is.

use std::collections::VecDeque;

/// Samples in a second. What speech models are made for.
pub const RATE: usize = 16_000;
/// 20 milliseconds.
const FRAME: usize = RATE / 50;
/// Kept from before speech starts, as its first sound is often quiet.
const BEFORE: usize = RATE * 3 / 10;
/// This many loud frames in a row are speech, and not a click.
const START: usize = 3;
/// A pause of this many frames ends what is said: 0.7 seconds.
const PAUSE: usize = 35;
/// Most models hear at most 30 seconds at once.
const LONGEST: usize = RATE * 25;
/// Loudness that is never speech, and that always is.
const QUIET: f32 = 150.0;
const LOUD: f32 = 1500.0;

/// Cuts sound into what was said between pauses. Silence is left out:
/// models tend to make up words for it.
pub struct Utterances {
    /// Not a whole frame yet.
    rest: Vec<i16>,
    /// What is being said, or what came just before.
    current: Vec<i16>,
    speaking: bool,
    loud: usize,
    quiet: usize,
    /// How loud it is when nobody speaks.
    noise: f32,
    done: VecDeque<Vec<i16>>,
}

impl Default for Utterances {
    fn default() -> Self {
        Utterances {
            rest: Vec::new(),
            current: Vec::new(),
            speaking: false,
            loud: 0,
            quiet: 0,
            noise: QUIET / 3.0,
            done: VecDeque::new(),
        }
    }
}

impl Utterances {
    pub fn push(&mut self, samples: &[i16]) {
        self.rest.extend_from_slice(samples);
        let rest = std::mem::take(&mut self.rest);
        let (frames, rest) = rest.as_chunks::<FRAME>();
        self.rest = rest.to_vec();
        frames.iter().for_each(|frame| self.add(frame));
    }

    fn add(&mut self, frame: &[i16]) {
        let power: f32 = frame.iter().map(|s| f32::from(*s).powi(2)).sum();
        let volume = (power / FRAME as f32).sqrt();
        let is_loud = volume > (self.noise * 3.0).clamp(QUIET, LOUD);
        // Quick to notice silence, and slow to take speech for noise.
        self.noise = match volume < self.noise {
            true => self.noise * 0.9 + volume * 0.1,
            false => (self.noise * 1.005).min(volume),
        }
        .max(1.0);
        self.current.extend_from_slice(frame);
        if !self.speaking {
            self.loud = if is_loud { self.loud + 1 } else { 0 };
            self.speaking = self.loud >= START;
            self.quiet = 0;
            let extra = self.current.len().saturating_sub(BEFORE);
            self.current.drain(..extra);
            return;
        }
        self.quiet = if is_loud { 0 } else { self.quiet + 1 };
        if self.quiet >= PAUSE {
            self.end();
        } else if self.current.len() >= LONGEST {
            // The rest becomes the next one.
            self.done.push_back(std::mem::take(&mut self.current));
        }
    }

    /// Nothing more belongs to what is being said.
    pub fn end(&mut self) {
        let all = std::mem::take(&mut self.current);
        if std::mem::take(&mut self.speaking) && !all.is_empty() {
            self.done.push_back(all);
        }
        (self.loud, self.quiet) = (0, 0);
    }

    /// What is being said right now.
    pub fn current(&self) -> Option<&[i16]> {
        (self.speaking && !self.current.is_empty()).then_some(&self.current)
    }

    /// The next one that was said to its end.
    pub fn next(&mut self) -> Option<Vec<i16>> {
        self.done.pop_front()
    }

    /// Seconds of speech that nobody has asked for yet.
    pub fn waiting(&self) -> usize {
        self.done.iter().map(Vec::len).sum::<usize>() / RATE
    }
}

/// Samples as a WAV file.
pub fn wav(samples: &[i16]) -> Vec<u8> {
    let size = (samples.len() * 2) as u32;
    let rate = RATE as u32;
    let mut file = wav_header(rate, size).to_vec();
    file.extend(samples.iter().flat_map(|s| s.to_le_bytes()));
    file
}

/// The start of a WAV file with one channel of 16 bits.
pub fn wav_header(rate: u32, size: u32) -> [u8; 44] {
    let mut header = [0; 44];
    header[..4].copy_from_slice(b"RIFF");
    header[4..8].copy_from_slice(&size.saturating_add(36).to_le_bytes());
    header[8..16].copy_from_slice(b"WAVEfmt ");
    header[16] = 16;
    header[20] = 1;
    header[22] = 1;
    header[24..28].copy_from_slice(&rate.to_le_bytes());
    header[28..32].copy_from_slice(&(rate * 2).to_le_bytes());
    header[32] = 2;
    header[34] = 16;
    header[36..40].copy_from_slice(b"data");
    header[40..].copy_from_slice(&size.to_le_bytes());
    header
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A tone, in milliseconds.
    fn tone(ms: usize, volume: f32) -> Vec<i16> {
        let samples = 0..RATE * ms / 1000;
        samples
            .map(|i| ((i as f32 * 0.2).sin() * volume) as i16)
            .collect()
    }

    fn lengths(sound: &[Vec<i16>]) -> Vec<usize> {
        let mut u = Utterances::default();
        // As a microphone sends it, not in whole frames.
        sound.concat().chunks(1000).for_each(|c| u.push(c));
        u.end();
        std::iter::from_fn(|| u.next())
            .map(|s| s.len() * 1000 / RATE)
            .collect()
    }

    #[test]
    fn speech_is_cut_at_pauses_and_silence_is_dropped() {
        let quiet = || tone(2000, 20.0);
        assert!(lengths(&[quiet()]).is_empty());
        let said = lengths(&[
            quiet(),
            tone(1000, 5000.0),
            tone(300, 20.0),
            tone(500, 5000.0),
            quiet(),
            tone(700, 5000.0),
        ]);
        assert_eq!(said.len(), 2, "a short pause does not end it: {said:?}");
        assert!((2400..2900).contains(&said[0]), "{said:?}");
        assert!((900..1100).contains(&said[1]), "{said:?}");
        assert!(lengths(&[quiet(), tone(30, 9000.0), quiet()]).is_empty());
    }

    #[test]
    fn a_noisy_room_is_not_speech_for_long() {
        let mut u = Utterances::default();
        u.push(&tone(20_000, 400.0));
        u.end();
        while u.next().is_some() {}
        u.push(&tone(5000, 400.0));
        assert!(u.current().is_none());
        u.push(&tone(500, 6000.0));
        assert!(u.current().is_some());
    }

    #[test]
    fn nothing_is_longer_than_models_can_hear() {
        let varied: Vec<Vec<i16>> = (0..60)
            .flat_map(|_| [tone(900, 6000.0), tone(100, 20.0)])
            .collect();
        let said = lengths(&varied);
        assert_eq!(said.len(), 3, "{said:?}");
        assert!(said.iter().sum::<usize>() > 59_000, "nothing is lost");
    }
}
