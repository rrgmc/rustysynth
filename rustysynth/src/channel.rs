#![allow(dead_code)]

#[derive(Debug, PartialEq, Eq)]
enum DataType {
    None,
    Rpn,
    Nrpn,
}

#[derive(Debug)]
#[non_exhaustive]
pub(crate) struct Channel {
    pub(crate) is_percussion_channel: bool,

    bank_number: i32,
    patch_number: i32,

    modulation: i16,
    volume: i16,
    pan: i16,
    expression: i16,
    hold_pedal: bool,

    /// How many times the hold pedal has gone from down to up on this channel.
    ///
    /// A voice whose note-off arrives under the pedal records this count and
    /// releases as soon as it differs, rather than waiting to observe the pedal
    /// itself up. `Voice::release_if_necessary` runs once per render block -
    /// 1.45 ms at 44.1 kHz and the default block size - and a sequencer writes a
    /// re-pedal as a pedal-up and a pedal-down on one tick, so the pedal is down
    /// at both ends of that block and the lift between them is invisible as a
    /// level. The count is what makes the lift an event.
    hold_pedal_lifts: u32,

    /// MIDI mono mode (CC126) rather than poly mode (CC127) - modes 4 and 3.
    ///
    /// The data byte of CC126 is "M", the number of channels the mono span
    /// covers, which only means something to a receiver that assigns several
    /// MIDI channels to one instrument. This synthesizer has sixteen
    /// independent channels, each its own basic channel, so M has nothing to
    /// say here and any CC126 means "this channel plays one note at a time".
    /// The raw byte is still recorded in `cc` below, so a modulator naming the
    /// controller still sees it.
    mono_mode: bool,

    /// Keys held on this channel while it is in mono mode, oldest first, with
    /// the velocity each arrived at. Only the last entry is sounding; the rest
    /// are what the channel falls back to as notes are released, which is what
    /// "last-note priority" means on a monophonic MIDI receiver.
    ///
    /// A fixed array rather than a `Vec` because this is reached from note-on:
    /// nothing on that path allocates. Sixteen is far past what a monophonic
    /// line does in practice - a slur holds two keys, a trill three - and the
    /// oldest entry is discarded if a file somehow exceeds it.
    mono_stack: [(u8, u8); Channel::MONO_STACK_LEN],
    mono_stack_len: usize,

    /// Raw 7-bit value of every controller, so that modulators can name one
    /// this synthesizer has no dedicated field for. CC1, CC7, CC10 and CC11
    /// are also tracked at 14 bits above and are read from there instead;
    /// their entries here are kept consistent but unused.
    cc: [u8; 128],
    channel_pressure: u8,
    poly_pressure: [u8; 128],

    rpn: i16,
    nrpn: i16,
    pitch_bend_range: i16,
    coarse_tune: i16,
    fine_tune: i16,

    /// Per-key coarse tune in semitones, from the Roland GS NRPN 18H "Drum
    /// Instrument Pitch Coarse". Zero for every key until a file asks.
    ///
    /// A drum part needs this because one key is one instrument: retuning a
    /// tom without moving the snare beside it is not something a channel-wide
    /// tune can express, which is why GS gave the parameter a key argument.
    key_tune: [i8; 128],

    pitch_bend: f32,

    last_data_type: DataType,
}

impl Channel {
    const MONO_STACK_LEN: usize = 16;

    const CC_MODULATION: usize = 1;
    const CC_VOLUME: usize = 7;
    const CC_PAN: usize = 10;
    const CC_EXPRESSION: usize = 11;
    const CC_HOLD_PEDAL: usize = 64;
    const CC_REVERB_SEND: usize = 91;
    const CC_CHORUS_SEND: usize = 93;

    pub(crate) fn new(is_percussion_channel: bool) -> Self {
        let mut channel = Self {
            is_percussion_channel,
            bank_number: 0,
            patch_number: 0,
            modulation: 0,
            volume: 0,
            pan: 0,
            expression: 0,
            hold_pedal: false,
            hold_pedal_lifts: 0,
            mono_mode: false,
            mono_stack: [(0, 0); Channel::MONO_STACK_LEN],
            mono_stack_len: 0,
            cc: [0; 128],
            channel_pressure: 0,
            poly_pressure: [0; 128],
            rpn: 0,
            nrpn: 0,
            pitch_bend_range: 0,
            coarse_tune: 0,
            fine_tune: 0,
            key_tune: [0; 128],
            pitch_bend: 0_f32,
            last_data_type: DataType::None,
        };

        channel.reset();

        channel
    }

    pub(crate) fn reset(&mut self) {
        self.bank_number = if self.is_percussion_channel { 128 } else { 0 };
        self.patch_number = 0;

        self.modulation = 0;
        self.volume = 100 << 7;
        self.pan = 64 << 7;
        self.expression = 127 << 7;
        self.write_hold_pedal(false);
        self.mono_mode = false;
        self.mono_stack_len = 0;

        self.cc = [0; 128];
        // Keep the raw entries for the 14-bit controllers consistent with the
        // fields above, and preserve the long-standing default of a nonzero
        // reverb send.
        self.cc[Channel::CC_MODULATION] = 0;
        self.cc[Channel::CC_VOLUME] = 100;
        self.cc[Channel::CC_PAN] = 64;
        self.cc[Channel::CC_EXPRESSION] = 127;
        self.cc[Channel::CC_REVERB_SEND] = 40;
        self.cc[Channel::CC_CHORUS_SEND] = 0;

        self.channel_pressure = 0;
        self.poly_pressure = [0; 128];

        self.rpn = -1;
        self.nrpn = -1;
        self.pitch_bend_range = 2 << 7;
        self.coarse_tune = 0;
        self.fine_tune = 8192;
        self.key_tune = [0; 128];

        self.pitch_bend = 0_f32;
    }

    pub(crate) fn reset_all_controllers(&mut self) {
        self.modulation = 0;
        self.expression = 127 << 7;
        self.write_hold_pedal(false);

        self.rpn = -1;
        self.nrpn = -1;

        self.pitch_bend = 0_f32;

        // `key_tune` deliberately survives, for the reason volume and pan do:
        // it is a part parameter rather than a controller, and GS clears it on
        // a GS reset, not on CC 121.

        // Mirror the above into the raw controller state, and reset the
        // pressures with it. Volume, pan and the effect sends are deliberately
        // left alone, matching both the GM spec and this method's existing
        // behavior. So is `mono_mode`: mono/poly is a channel *mode*, not a
        // controller, and is not on the GM Reset All Controllers list. A file
        // that declares mono in its header and sends CC121 mid-song has to
        // stay mono.
        self.cc[Channel::CC_MODULATION] = 0;
        self.cc[Channel::CC_EXPRESSION] = 127;
        self.cc[Channel::CC_HOLD_PEDAL] = 0;

        self.channel_pressure = 0;
        self.poly_pressure = [0; 128];
    }

    // MIDI data bytes are seven bits by definition, but a malformed file can
    // still deliver a larger one - the corpus has files where a byte lands in
    // CC11 as 255. Left unmasked that made `expression` 1.99 rather than at
    // most 1, and the old `(volume * expression)^2` channel gain turned it into
    // a 2.4x boost that clipped. Masking here keeps every controller inside
    // the range its getters promise.
    pub(crate) fn set_bank(&mut self, value: i32) {
        self.bank_number = value;

        if self.is_percussion_channel {
            self.bank_number += 128;
        }
    }

    /// Makes the channel a percussion channel or a melodic one, keeping the
    /// bank select and the program: a drum kit is chosen by program, as on the
    /// percussion channel. The bank moves to or from the drum banks (128 and
    /// up) as `set_bank` would have put it.
    pub(crate) fn set_percussion(&mut self, percussion: bool) {
        if percussion == self.is_percussion_channel {
            return;
        }
        self.is_percussion_channel = percussion;
        if percussion {
            self.bank_number += 128;
        } else {
            self.bank_number -= 128;
        }
    }

    pub(crate) fn set_patch(&mut self, value: i32) {
        self.patch_number = value;
    }

    pub(crate) fn set_modulation_coarse(&mut self, value: i32) {
        self.modulation = (self.modulation & 0x7F) | ((value & 0x7F) << 7) as i16;
    }

    pub(crate) fn set_modulation_fine(&mut self, value: i32) {
        self.modulation = (((self.modulation as i32) & 0xFF80) | (value & 0x7F)) as i16;
    }

    pub(crate) fn set_volume_coarse(&mut self, value: i32) {
        self.volume = (self.volume & 0x7F) | ((value & 0x7F) << 7) as i16;
    }

    pub(crate) fn set_volume_fine(&mut self, value: i32) {
        self.volume = (((self.volume as i32) & 0xFF80) | (value & 0x7F)) as i16;
    }

    pub(crate) fn set_pan_coarse(&mut self, value: i32) {
        self.pan = (self.pan & 0x7F) | ((value & 0x7F) << 7) as i16;
    }

    pub(crate) fn set_pan_fine(&mut self, value: i32) {
        self.pan = (((self.pan as i32) & 0xFF80) | (value & 0x7F)) as i16;
    }

    pub(crate) fn set_expression_coarse(&mut self, value: i32) {
        self.expression = (self.expression & 0x7F) | ((value & 0x7F) << 7) as i16;
    }

    pub(crate) fn set_expression_fine(&mut self, value: i32) {
        self.expression = (((self.expression as i32) & 0xFF80) | (value & 0x7F)) as i16;
    }

    /// Moves the pedal, tallying a lift as it goes.
    ///
    /// The only writer of `hold_pedal`, so nothing can change the pedal's
    /// position without the lift being counted - Reset All Controllers and a
    /// full reset included, both of which lift a pedal that was down.
    ///
    /// `wrapping_add` because this runs on the audio thread under debug
    /// assertions. A wrapped count is harmless: it is only ever compared for
    /// inequality against a count a voice took moments earlier.
    fn write_hold_pedal(&mut self, down: bool) {
        if self.hold_pedal && !down {
            self.hold_pedal_lifts = self.hold_pedal_lifts.wrapping_add(1);
        }

        self.hold_pedal = down;
    }

    pub(crate) fn set_hold_pedal(&mut self, value: i32) {
        self.write_hold_pedal(value >= 64);
    }

    /// Selects mono mode (CC126) or poly mode (CC127).
    ///
    /// Takes a `bool` rather than the data byte every other setter here takes,
    /// because it is the *controller number* that picks the mode.
    pub(crate) fn set_mono_mode(&mut self, value: bool) {
        self.mono_mode = value;
    }

    /// Records a key as held, as the newest. A key already on the stack moves
    /// to the top rather than appearing twice, so a repeated note-on without
    /// its note-off cannot make the channel fall back to itself.
    pub(crate) fn mono_push(&mut self, key: i32, velocity: i32) {
        self.mono_remove(key);

        if self.mono_stack_len == Channel::MONO_STACK_LEN {
            self.mono_stack.copy_within(1.., 0);
            self.mono_stack_len -= 1;
        }

        self.mono_stack[self.mono_stack_len] = ((key & 0x7F) as u8, (velocity & 0x7F) as u8);
        self.mono_stack_len += 1;
    }

    /// Forgets a held key, wherever it sits in the stack.
    pub(crate) fn mono_remove(&mut self, key: i32) {
        let key = (key & 0x7F) as u8;
        if let Some(at) = self.mono_stack[..self.mono_stack_len]
            .iter()
            .position(|entry| entry.0 == key)
        {
            self.mono_stack.copy_within(at + 1..self.mono_stack_len, at);
            self.mono_stack_len -= 1;
        }
    }

    pub(crate) fn mono_clear(&mut self) {
        self.mono_stack_len = 0;
    }

    /// The key the channel should be sounding: the most recently held one.
    pub(crate) fn mono_top(&self) -> Option<(i32, i32)> {
        self.mono_stack_len
            .checked_sub(1)
            .map(|at| (self.mono_stack[at].0 as i32, self.mono_stack[at].1 as i32))
    }

    pub(crate) fn set_reverb_send(&mut self, value: i32) {
        self.cc[Channel::CC_REVERB_SEND] = (value & 0x7F) as u8;
    }

    pub(crate) fn set_chorus_send(&mut self, value: i32) {
        self.cc[Channel::CC_CHORUS_SEND] = (value & 0x7F) as u8;
    }

    /// Records a controller this synthesizer has no dedicated field for, so
    /// that a font modulator naming it can be honored.
    pub(crate) fn set_cc(&mut self, index: i32, value: i32) {
        if (0..128).contains(&index) {
            self.cc[index as usize] = (value & 0x7F) as u8;
        }
    }

    pub(crate) fn set_channel_pressure(&mut self, value: i32) {
        self.channel_pressure = (value & 0x7F) as u8;
    }

    pub(crate) fn set_poly_pressure(&mut self, key: i32, value: i32) {
        if (0..128).contains(&key) {
            self.poly_pressure[key as usize] = (value & 0x7F) as u8;
        }
    }

    // The parameter selectors and the data entries were the last controllers
    // reached by a raw value. Everything else was masked above because the
    // corpus delivers bytes with the high bit set; these were missed, and they
    // are the ones where an unmasked byte does lasting damage. 255 into CC 6
    // under RPN 0 made `get_pitch_bend_range` 255 semitones, and under RPN 1 it
    // detuned the channel by nearly three semitones for the rest of the file.
    // `(value << 7) as i16` also overflowed for anything from 256 up, which
    // `process_midi_message` will pass through unchecked.
    pub(crate) fn set_rpn_coarse(&mut self, value: i32) {
        self.rpn = (self.rpn & 0x7F) | ((value & 0x7F) << 7) as i16;
        self.last_data_type = DataType::Rpn;
    }

    pub(crate) fn set_rpn_fine(&mut self, value: i32) {
        self.rpn = (((self.rpn as i32) & 0xFF80) | (value & 0x7F)) as i16;
        self.last_data_type = DataType::Rpn;
    }

    pub(crate) fn set_nrpn_coarse(&mut self, value: i32) {
        self.nrpn = (self.nrpn & 0x7F) | ((value & 0x7F) << 7) as i16;
        self.last_data_type = DataType::Nrpn;
    }

    pub(crate) fn set_nrpn_fine(&mut self, value: i32) {
        self.nrpn = (((self.nrpn as i32) & 0xFF80) | (value & 0x7F)) as i16;
        self.last_data_type = DataType::Nrpn;
    }

    pub(crate) fn data_entry_coarse(&mut self, value: i32) {
        let value = value & 0x7F;

        if self.last_data_type == DataType::Nrpn {
            self.nrpn_data_entry_coarse(value);
            return;
        }

        if self.last_data_type != DataType::Rpn {
            return;
        }

        if self.rpn == 0 {
            self.pitch_bend_range = (self.pitch_bend_range & 0x7F) | (value << 7) as i16;
        } else if self.rpn == 1 {
            self.fine_tune = (self.fine_tune & 0x7F) | (value << 7) as i16;
        } else if self.rpn == 2 {
            self.coarse_tune = (value - 64) as i16;
        }
    }

    /// The one NRPN this synthesizer acts on: Roland GS 18H, drum instrument
    /// pitch coarse.
    ///
    /// The parameter's LSB is a key number rather than part of the parameter
    /// id, and the value is an offset around 40H. Everything else GS defines
    /// here - vibrato rate, TVF cutoff, envelope times, per-key level and pan -
    /// is still accepted and dropped, which is what the old blanket discard
    /// did to this one too. It cost the corpus real notes: the karaoke file
    /// this came from retunes a kick, a snare, a tom and two agogo bells, and
    /// with the agogos nine semitones out that is 915 of its 1982 percussion
    /// notes at the wrong pitch.
    fn nrpn_data_entry_coarse(&mut self, value: i32) {
        const DRUM_PITCH_COARSE: i32 = 0x18;

        let parameter = ((self.nrpn as i32) >> 7) & 0x7F;
        let key = (self.nrpn as i32) & 0x7F;

        if parameter == DRUM_PITCH_COARSE {
            self.key_tune[key as usize] = (value - 64).clamp(-64, 63) as i8;
        }
    }

    pub(crate) fn data_entry_fine(&mut self, value: i32) {
        let value = value & 0x7F;

        if self.last_data_type != DataType::Rpn {
            return;
        }

        if self.rpn == 0 {
            self.pitch_bend_range = (((self.pitch_bend_range as i32) & 0xFF80) | value) as i16;
        } else if self.rpn == 1 {
            self.fine_tune = (((self.fine_tune as i32) & 0xFF80) | value) as i16;
        }
    }

    pub(crate) fn set_pitch_bend(&mut self, value1: i32, value2: i32) {
        self.pitch_bend = (1_f32 / 8192_f32) * ((value1 | (value2 << 7)) - 8192) as f32;
    }

    pub(crate) fn get_bank_number(&self) -> i32 {
        self.bank_number
    }

    pub(crate) fn get_patch_number(&self) -> i32 {
        self.patch_number
    }

    pub(crate) fn get_modulation(&self) -> f32 {
        (50_f32 / 16383_f32) * self.modulation as f32
    }

    pub(crate) fn get_volume(&self) -> f32 {
        (1_f32 / 16383_f32) * self.volume as f32
    }

    pub(crate) fn get_pan(&self) -> f32 {
        (100_f32 / 16383_f32) * self.pan as f32 - 50_f32
    }

    pub(crate) fn get_expression(&self) -> f32 {
        (1_f32 / 16383_f32) * self.expression as f32
    }

    pub(crate) fn get_hold_pedal(&self) -> bool {
        self.hold_pedal
    }

    /// The lift tally described on `hold_pedal_lifts`. Monotonic for the life of
    /// the channel: a reset moves the pedal and deliberately does not zero the
    /// count, because a count a voice has latched that compares equal again is a
    /// voice that never releases.
    pub(crate) fn get_hold_pedal_lifts(&self) -> u32 {
        self.hold_pedal_lifts
    }

    pub(crate) fn get_mono_mode(&self) -> bool {
        self.mono_mode
    }

    pub(crate) fn get_reverb_send(&self) -> f32 {
        (1_f32 / 127_f32) * self.cc[Channel::CC_REVERB_SEND] as f32
    }

    pub(crate) fn get_chorus_send(&self) -> f32 {
        (1_f32 / 127_f32) * self.cc[Channel::CC_CHORUS_SEND] as f32
    }

    pub(crate) fn get_cc(&self, index: u8) -> u8 {
        self.cc[(index & 0x7F) as usize]
    }

    pub(crate) fn get_channel_pressure(&self) -> u8 {
        self.channel_pressure
    }

    pub(crate) fn get_poly_pressure(&self, key: i32) -> u8 {
        if (0..128).contains(&key) {
            self.poly_pressure[key as usize]
        } else {
            0
        }
    }

    /// Modulation depth as a plain 0..1 fraction, for modulator sources.
    /// `get_modulation` returns cents instead, for the legacy vibrato path.
    pub(crate) fn get_modulation_normalized(&self) -> f32 {
        (1_f32 / 16383_f32) * self.modulation as f32
    }

    /// Pan as a 0..1 fraction rather than the -50..50 that `get_pan` returns.
    pub(crate) fn get_pan_normalized(&self) -> f32 {
        (1_f32 / 16383_f32) * self.pan as f32
    }

    /// Pitch wheel deflection as a 0..1 fraction, centred at 0.5, which is
    /// what a modulator source expects. `get_pitch_bend` returns semitones.
    pub(crate) fn get_pitch_bend_normalized(&self) -> f32 {
        0.5_f32 * (self.pitch_bend + 1_f32)
    }

    pub(crate) fn get_pitch_bend_range(&self) -> f32 {
        (self.pitch_bend_range >> 7) as f32 + 0.01_f32 * (self.pitch_bend_range & 0x7F) as f32
    }

    pub(crate) fn get_tune(&self) -> f32 {
        self.coarse_tune as f32 + (1_f32 / 8192_f32) * (self.fine_tune - 8192) as f32
    }

    /// Semitones this key alone is retuned by, from GS NRPN 18H.
    ///
    /// Gated on the channel currently holding a drum kit, because that is what
    /// the parameter means. On a melodic part the same key numbers are pitches
    /// that the font already tunes, so honoring a stray write there would
    /// transpose real notes for no reason.
    pub(crate) fn get_key_tune(&self, key: i32) -> f32 {
        if self.bank_number < 128 || !(0..128).contains(&key) {
            return 0_f32;
        }

        self.key_tune[key as usize] as f32
    }

    pub(crate) fn get_pitch_bend(&self) -> f32 {
        self.get_pitch_bend_range() * self.pitch_bend
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The effect sends are stored in the raw controller array now rather than
    /// in fields of their own, so the long-standing quirk that a reset leaves
    /// the reverb send at 40 has to survive the move.
    #[test]
    fn reset_leaves_the_reverb_send_at_forty() {
        let mut channel = Channel::new(false);

        channel.set_reverb_send(0);
        assert_eq!(channel.get_reverb_send(), 0_f32);

        channel.reset();
        assert_eq!(channel.get_cc(91), 40);
        assert!((channel.get_reverb_send() - 40_f32 / 127_f32).abs() < 1.0e-6);
        assert_eq!(channel.get_chorus_send(), 0_f32);
    }

    /// Reset all controllers deliberately preserves volume, pan and the sends.
    /// A modulator reading any of them has to see the same value the dedicated
    /// getter does.
    #[test]
    fn reset_all_controllers_preserves_volume_pan_and_sends() {
        let mut channel = Channel::new(false);

        channel.set_volume_coarse(90);
        channel.set_pan_coarse(20);
        channel.set_reverb_send(100);
        channel.set_chorus_send(80);
        channel.set_cc(91, 100);
        channel.set_cc(93, 80);
        channel.set_modulation_coarse(64);
        channel.set_cc(1, 64);
        channel.set_channel_pressure(90);
        channel.set_poly_pressure(60, 70);

        channel.reset_all_controllers();

        assert_eq!(channel.get_cc(91), 100);
        assert_eq!(channel.get_cc(93), 80);
        assert!((channel.get_volume() - (90 << 7) as f32 / 16383_f32).abs() < 1.0e-6);
        assert!(
            (channel.get_pan() - ((100_f32 / 16383_f32) * (20 << 7) as f32 - 50_f32)).abs()
                < 1.0e-4
        );

        // Modulation, expression and both pressures are reset.
        assert_eq!(channel.get_modulation(), 0_f32);
        assert_eq!(channel.get_cc(1), 0);
        assert_eq!(channel.get_cc(11), 127);
        assert_eq!(channel.get_channel_pressure(), 0);
        assert_eq!(channel.get_poly_pressure(60), 0);
    }

    /// A modulator may name any controller, including ones out of range and
    /// ones this synthesizer has no dedicated handling for.
    #[test]
    fn arbitrary_controllers_are_recorded_and_read_back() {
        let mut channel = Channel::new(false);

        channel.set_cc(74, 100);
        assert_eq!(channel.get_cc(74), 100);

        // Values are masked to seven bits, and out-of-range indices are
        // ignored rather than panicking.
        channel.set_cc(74, 200);
        assert_eq!(channel.get_cc(74), 200 & 0x7F);
        channel.set_cc(-1, 100);
        channel.set_cc(999, 100);

        channel.set_poly_pressure(-5, 100);
        channel.set_poly_pressure(999, 100);
        assert_eq!(channel.get_poly_pressure(-5), 0);
        assert_eq!(channel.get_poly_pressure(999), 0);
    }

    /// Pitch wheel sensitivity is read through the fractional accessor, not by
    /// shifting the raw value, so an RPN 0 fine adjustment is not silently
    /// dropped.
    #[test]
    fn pitch_bend_normalization_spans_zero_to_one() {
        let mut channel = Channel::new(false);

        channel.set_pitch_bend(0, 0);
        assert!(channel.get_pitch_bend_normalized().abs() < 1.0e-4);

        channel.set_pitch_bend(0, 64);
        assert!((channel.get_pitch_bend_normalized() - 0.5_f32).abs() < 1.0e-4);

        channel.set_pitch_bend(0x7F, 0x7F);
        assert!((channel.get_pitch_bend_normalized() - 1_f32).abs() < 1.0e-3);
    }

    /// CC126 and CC127 select a channel *mode*, not a controller value. A
    /// reset returns the channel to poly, which is the GM power-up default,
    /// but Reset All Controllers deliberately does not - a file that declares
    /// mono in its header and sends CC121 mid-song has to stay mono.
    #[test]
    fn mono_mode_survives_reset_all_controllers_but_not_reset() {
        let mut channel = Channel::new(false);
        assert!(!channel.get_mono_mode());

        channel.set_mono_mode(true);
        assert!(channel.get_mono_mode());

        channel.reset_all_controllers();
        assert!(channel.get_mono_mode());

        // The hold pedal is the deliberate contrast: it *is* a controller, so
        // Reset All Controllers clears it while mono mode survives.
        channel.set_hold_pedal(127);
        channel.reset_all_controllers();
        assert!(!channel.get_hold_pedal());
        assert!(channel.get_mono_mode());

        channel.reset();
        assert!(!channel.get_mono_mode());
    }

    /// The tally counts a lift however the pedal goes up, because a file that
    /// resets the controllers and re-presses on one tick is the same defect as
    /// one that lifts and re-presses. It is what a voice compares against to
    /// release on a lift it could not observe as a position.
    #[test]
    fn every_way_the_pedal_goes_up_is_counted_once() {
        let mut channel = Channel::new(false);
        assert_eq!(channel.get_hold_pedal_lifts(), 0);

        channel.set_hold_pedal(127);
        channel.set_hold_pedal(127);
        assert_eq!(channel.get_hold_pedal_lifts(), 0, "no transition, no lift");

        channel.set_hold_pedal(0);
        assert_eq!(channel.get_hold_pedal_lifts(), 1);
        channel.set_hold_pedal(0);
        assert_eq!(channel.get_hold_pedal_lifts(), 1);

        channel.set_hold_pedal(127);
        channel.reset_all_controllers();
        assert_eq!(channel.get_hold_pedal_lifts(), 2);

        channel.set_hold_pedal(127);
        channel.reset();
        assert_eq!(
            channel.get_hold_pedal_lifts(),
            3,
            "and a reset does not zero it"
        );
    }

    /// A malformed MIDI file can deliver a data byte with the high bit set.
    /// The corpus has files that land 255 in CC11, and unmasked that made
    /// `expression` 1.99 rather than at most 1 - which the old squared channel
    /// gain turned into a 2.4x boost that clipped.
    #[test]
    fn out_of_range_controller_values_cannot_exceed_full_scale() {
        let mut channel = Channel::new(false);

        channel.set_expression_coarse(255);
        assert!(channel.get_expression() <= 1_f32);
        assert!((channel.get_expression() - (127 << 7) as f32 / 16383_f32).abs() < 1.0e-6);

        channel.set_volume_coarse(255);
        assert!(channel.get_volume() <= 1_f32);

        channel.set_modulation_coarse(255);
        assert!(channel.get_modulation() <= 50_f32);

        channel.set_pan_coarse(255);
        assert!(channel.get_pan() <= 50_f32);

        channel.set_expression_fine(255);
        channel.set_volume_fine(255);
        assert!(channel.get_expression() <= 1_f32);
        assert!(channel.get_volume() <= 1_f32);

        channel.set_reverb_send(255);
        channel.set_chorus_send(255);
        assert!(channel.get_reverb_send() <= 1_f32);
        assert!(channel.get_chorus_send() <= 1_f32);
    }

    /// Selects GS NRPN 18H for `key` and writes `value`, the way a GS file
    /// does: parameter MSB, parameter LSB, then data entry.
    fn drum_pitch(channel: &mut Channel, key: i32, value: i32) {
        channel.set_nrpn_coarse(0x18);
        channel.set_nrpn_fine(key);
        channel.data_entry_coarse(value);
    }

    #[test]
    fn a_drum_key_can_be_retuned_on_its_own() {
        let mut channel = Channel::new(true);

        drum_pitch(&mut channel, 40, 60);
        drum_pitch(&mut channel, 47, 66);

        assert_eq!(channel.get_key_tune(40), -4_f32);
        assert_eq!(channel.get_key_tune(47), 2_f32);

        // The point of the parameter is that it moves one key and not the
        // neighbours, and that it does not become a channel-wide tune.
        assert_eq!(channel.get_key_tune(41), 0_f32);
        assert_eq!(channel.get_tune(), 0_f32);
    }

    #[test]
    fn a_melodic_channel_ignores_the_drum_pitch_parameter() {
        // The same key numbers are real pitches on a melodic part, so a stray
        // write must not transpose them.
        let mut channel = Channel::new(false);

        drum_pitch(&mut channel, 40, 60);

        assert_eq!(channel.get_key_tune(40), 0_f32);
    }

    #[test]
    fn selecting_an_nrpn_still_does_not_leak_into_the_rpn_parameters() {
        // The reason every NRPN value used to be discarded: the data entry
        // that follows one must not be read as pitch bend sensitivity. That
        // has to keep holding now that one NRPN is acted on, and an RPN
        // selected afterwards has to work again - which is the exact sequence
        // the karaoke corpus sends.
        let mut channel = Channel::new(false);

        drum_pitch(&mut channel, 40, 127);
        assert_eq!(channel.get_pitch_bend_range(), 2_f32);
        assert_eq!(channel.get_tune(), 0_f32);

        channel.set_rpn_coarse(0);
        channel.set_rpn_fine(0);
        channel.data_entry_coarse(12);
        assert_eq!(channel.get_pitch_bend_range(), 12_f32);
    }

    #[test]
    fn the_parameter_selectors_and_data_entries_are_masked_too() {
        // These were the last controllers reached by a raw value, and the ones
        // where an out-of-range byte does lasting damage: an unmasked 255 into
        // CC 6 under RPN 0 asked for a 255 semitone bend range, and under RPN 1
        // detuned the channel for the rest of the file.
        let mut channel = Channel::new(false);

        channel.set_rpn_coarse(0);
        channel.set_rpn_fine(0);
        channel.data_entry_coarse(255);
        assert!(channel.get_pitch_bend_range() <= 127_f32);

        channel.set_rpn_coarse(0);
        channel.set_rpn_fine(1);
        channel.data_entry_coarse(255);
        channel.data_entry_fine(255);
        assert!(channel.get_tune().abs() <= 1_f32);

        // And a selector out of range must not overflow the packed register.
        channel.set_rpn_coarse(511);
        channel.set_rpn_fine(511);
        channel.data_entry_coarse(64);
        assert!(channel.get_pitch_bend_range() <= 127_f32);
    }

    #[test]
    fn a_retuned_drum_key_survives_reset_all_controllers_but_not_reset() {
        // It is a part parameter rather than a controller, which is the same
        // reason volume and pan survive CC 121.
        let mut channel = Channel::new(true);

        drum_pitch(&mut channel, 40, 60);

        channel.reset_all_controllers();
        assert_eq!(channel.get_key_tune(40), -4_f32);

        channel.reset();
        assert_eq!(channel.get_key_tune(40), 0_f32);
    }
}
