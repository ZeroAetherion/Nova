//! A tiny H.264 encoder for one picture: the Phase 1 test pattern.
//!
//! The Linux host has no capture or hardware encoder yet, but the Master still
//! needs real, decodable H.264 to prove the stream end to end (Moonlight, Echo,
//! FEC, sealing, the client's decoder). This writes it directly — no codec
//! library, no allocation beyond the output — because the picture is chosen to
//! be trivially codable:
//!
//! - **A mid-grey background**, every macroblock `I_16x16` with DC prediction
//!   and no residual. DC prediction of a macroblock with no neighbours is 128,
//!   and a neighbour that is itself 128 predicts 128, so the whole frame
//!   decodes to grey from five to ten bits per macroblock.
//! - **A bouncing block of tiles**, each macroblock `I_PCM` (raw samples). Every
//!   tile carries a one-pixel grey (128) right column and bottom row, which is
//!   exactly the edge an `I_16x16` neighbour predicts from, so the grey
//!   background stays exactly grey around it. The colour changes at each bounce.
//! - **P-frames** are `P_Skip` runs (zero motion, copy the reference) with
//!   `I_PCM` macroblocks only where the picture changed. A still frame is a few
//!   bytes, a moving one a few kilobytes — the shape a real desktop has.
//!
//! Constrained Baseline, CAVLC, one slice per picture, one reference frame,
//! POC type 2 (output order = decode order), deblocking off (so no edge is
//! ever filtered into a neighbour), BT.709 limited range. Everything a
//! GameStream or Echo client needs: SPS + PPS ahead of every IDR, Annex B
//! start codes, emulation prevention.

/// One encoded picture, Annex B.
pub struct EncodedFrame {
    pub data: Vec<u8>,
    pub idr: bool,
}

/// What a macroblock shows. Compared against what the decoder holds to decide
/// which macroblocks a P-frame must carry.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Mb {
    Grey,
    Tile(u8),
}

/// BT.709 limited-range (Y, Cb, Cr): red, green, blue, yellow, cyan, magenta.
const COLOURS: [(u8, u8, u8); 6] = [
    (63, 102, 240),
    (173, 42, 26),
    (32, 240, 118),
    (219, 16, 138),
    (188, 154, 16),
    (78, 214, 230),
];
const GREY: u8 = 128;

/// `log2_max_frame_num_minus4 = 12`, i.e. a 16-bit `frame_num`.
const FRAME_NUM_BITS: u32 = 16;

pub struct TestPattern {
    width: u32,
    height: u32,
    mbw: usize,
    mbh: usize,
    level_idc: u8,
    /// Block of `size × size` macroblocks, top-left at (`x`, `y`).
    size: usize,
    x: usize,
    y: usize,
    forward: bool,
    colour: u8,
    /// Frames between one-macroblock moves.
    move_every: u32,
    since_move: u32,
    /// What the decoder holds, after the last frame emitted.
    held: Vec<Mb>,
    need_idr: bool,
    frame_num: u32,
    idr_pic_id: u32,
}

impl TestPattern {
    /// `width`/`height` in pixels (cropped to the nearest even size), `fps` only sets
    /// how fast the block travels: about twenty macroblocks a second.
    pub fn new(width: u32, height: u32, fps: u32) -> Self {
        let width = width.clamp(16, 8192);
        let height = height.clamp(16, 8192);
        let mbw = width.div_ceil(16) as usize;
        let mbh = height.div_ceil(16) as usize;
        let size = (mbh / 8).clamp(1, mbw.min(mbh));
        Self {
            width,
            height,
            mbw,
            mbh,
            level_idc: level_for(mbw * mbh, fps.max(1)),
            size,
            x: 0,
            y: (mbh - size) / 2,
            forward: true,
            colour: 0,
            move_every: (fps / 20).max(1),
            since_move: 0,
            held: vec![Mb::Grey; mbw * mbh],
            need_idr: true,
            frame_num: 0,
            idr_pic_id: 0,
        }
    }

    pub fn width(&self) -> u32 {
        self.width
    }

    pub fn height(&self) -> u32 {
        self.height
    }

    /// Make the next frame an IDR (a client keyframe request, a repair, a new
    /// session).
    pub fn request_idr(&mut self) {
        self.need_idr = true;
    }

    /// Advance the animation one frame and encode it.
    pub fn next_frame(&mut self) -> EncodedFrame {
        self.step();
        let wanted = self.picture();
        if self.need_idr {
            self.need_idr = false;
            self.frame_num = 0;
            let data = self.encode_idr(&wanted);
            self.idr_pic_id = (self.idr_pic_id + 1) % 65536;
            self.held = wanted;
            EncodedFrame { data, idr: true }
        } else {
            self.frame_num = (self.frame_num + 1) % (1 << FRAME_NUM_BITS);
            let data = self.encode_p(&wanted);
            self.held = wanted;
            EncodedFrame { data, idr: false }
        }
    }

    fn step(&mut self) {
        self.since_move += 1;
        if self.since_move < self.move_every || self.mbw <= self.size {
            return;
        }
        self.since_move = 0;
        let last = self.mbw - self.size;
        if (self.forward && self.x == last) || (!self.forward && self.x == 0) {
            self.forward = !self.forward;
            self.colour = (self.colour + 1) % COLOURS.len() as u8;
        }
        if self.forward {
            self.x += 1;
        } else {
            self.x -= 1;
        }
    }

    fn picture(&self) -> Vec<Mb> {
        let mut p = vec![Mb::Grey; self.mbw * self.mbh];
        for row in self.y..self.y + self.size {
            for col in self.x..self.x + self.size {
                p[row * self.mbw + col] = Mb::Tile(self.colour);
            }
        }
        p
    }

    fn encode_idr(&self, pic: &[Mb]) -> Vec<u8> {
        let mut out = Vec::with_capacity(64 + pic.len() * 2);
        write_nal(&mut out, 3, 7, &self.sps());
        write_nal(&mut out, 3, 8, &pps());

        let mut w = BitWriter::default();
        w.ue(0); // first_mb_in_slice
        w.ue(7); // slice_type: I, all slices
        w.ue(0); // pic_parameter_set_id
        w.u(FRAME_NUM_BITS, 0); // frame_num
        w.ue(self.idr_pic_id);
        // dec_ref_pic_marking (IDR)
        w.u(1, 0); // no_output_of_prior_pics_flag
        w.u(1, 0); // long_term_reference_flag
        w.se(0); // slice_qp_delta
        w.ue(1); // disable_deblocking_filter_idc

        for (addr, mb) in pic.iter().enumerate() {
            match *mb {
                Mb::Grey => {
                    // I_16x16, DC prediction, no coded luma/chroma: mb_type 3.
                    w.ue(3);
                    w.ue(0); // intra_chroma_pred_mode: DC
                    w.se(0); // mb_qp_delta
                    // Intra16x16DCLevel: coeff_token for TotalCoeff 0 at nC.
                    let nc = self.dc_nc(pic, addr);
                    match nc {
                        0..=1 => w.u(1, 0b1),
                        2..=3 => w.u(2, 0b11),
                        4..=7 => w.u(4, 0b1111),
                        _ => w.u(6, 0b000011),
                    }
                }
                Mb::Tile(c) => {
                    w.ue(25); // I_PCM in an I slice
                    write_pcm(&mut w, c);
                }
            }
        }
        let mut rbsp = w;
        rbsp.trailing_bits();
        write_nal(&mut out, 3, 5, &rbsp.buf);
        out
    }

    fn encode_p(&self, pic: &[Mb]) -> Vec<u8> {
        let mut w = BitWriter::default();
        w.ue(0); // first_mb_in_slice
        w.ue(5); // slice_type: P, all slices
        w.ue(0); // pic_parameter_set_id
        w.u(FRAME_NUM_BITS, self.frame_num);
        w.u(1, 0); // num_ref_idx_active_override_flag
        w.u(1, 0); // ref_pic_list_modification_flag_l0
        w.u(1, 0); // adaptive_ref_pic_marking_mode_flag: sliding window
        w.se(0); // slice_qp_delta
        w.ue(1); // disable_deblocking_filter_idc

        let mut skip = 0u32;
        for (addr, mb) in pic.iter().enumerate() {
            if *mb == self.held[addr] {
                skip += 1;
                continue;
            }
            w.ue(skip); // mb_skip_run
            skip = 0;
            w.ue(30); // I_PCM in a P slice (5 + 25)
            write_pcm(&mut w, match *mb {
                Mb::Tile(c) => c,
                Mb::Grey => u8::MAX,
            });
        }
        // A trailing run is written only if it is not empty: after a coded
        // final macroblock the slice simply ends.
        if skip > 0 {
            w.ue(skip);
        }
        w.trailing_bits();
        let mut out = Vec::with_capacity(w.buf.len() + 8);
        write_nal(&mut out, 2, 1, &w.buf);
        out
    }

    /// nC for a macroblock's Intra16x16DCLevel block (luma block 0): from the
    /// left and upper neighbours' adjoining 4x4 blocks. An `I_PCM` neighbour
    /// counts 16; a grey one coded no luma coefficients and counts 0.
    fn dc_nc(&self, pic: &[Mb], addr: usize) -> u32 {
        let count = |mb: Mb| if matches!(mb, Mb::Tile(_)) { 16 } else { 0 };
        let left = (addr % self.mbw > 0).then(|| count(pic[addr - 1]));
        let up = (addr >= self.mbw).then(|| count(pic[addr - self.mbw]));
        match (left, up) {
            (Some(a), Some(b)) => (a + b + 1) >> 1,
            (Some(n), None) | (None, Some(n)) => n,
            (None, None) => 0,
        }
    }

    fn sps(&self) -> Vec<u8> {
        let mut w = BitWriter::default();
        w.u(8, 66); // profile_idc: Baseline
        w.u(8, 0b1100_0000); // constraint_set0 + set1: Constrained Baseline
        w.u(8, u32::from(self.level_idc));
        w.ue(0); // seq_parameter_set_id
        w.ue(FRAME_NUM_BITS - 4); // log2_max_frame_num_minus4
        w.ue(2); // pic_order_cnt_type: output order = decode order
        w.ue(1); // max_num_ref_frames
        w.u(1, 0); // gaps_in_frame_num_value_allowed_flag
        w.ue(self.mbw as u32 - 1);
        w.ue(self.mbh as u32 - 1);
        w.u(1, 1); // frame_mbs_only_flag
        w.u(1, 1); // direct_8x8_inference_flag
        let crop_right = (self.mbw as u32 * 16 - self.width) / 2;
        let crop_bottom = (self.mbh as u32 * 16 - self.height) / 2;
        if crop_right > 0 || crop_bottom > 0 {
            w.u(1, 1);
            w.ue(0);
            w.ue(crop_right);
            w.ue(0);
            w.ue(crop_bottom);
        } else {
            w.u(1, 0);
        }
        // VUI: BT.709 limited range, and "no reordering, one frame buffered",
        // so a decoder outputs each picture the moment it is decoded.
        w.u(1, 1); // vui_parameters_present_flag
        w.u(1, 0); // aspect_ratio_info_present_flag
        w.u(1, 0); // overscan_info_present_flag
        w.u(1, 1); // video_signal_type_present_flag
        w.u(3, 5); // video_format: unspecified
        w.u(1, 0); // video_full_range_flag
        w.u(1, 1); // colour_description_present_flag
        w.u(8, 1); // colour_primaries: BT.709
        w.u(8, 1); // transfer_characteristics: BT.709
        w.u(8, 1); // matrix_coefficients: BT.709
        w.u(1, 0); // chroma_loc_info_present_flag
        w.u(1, 0); // timing_info_present_flag
        w.u(1, 0); // nal_hrd_parameters_present_flag
        w.u(1, 0); // vcl_hrd_parameters_present_flag
        w.u(1, 0); // pic_struct_present_flag
        w.u(1, 1); // bitstream_restriction_flag
        w.u(1, 1); // motion_vectors_over_pic_boundaries_flag
        w.ue(0); // max_bytes_per_pic_denom
        w.ue(0); // max_bits_per_mb_denom
        w.ue(15); // log2_max_mv_length_horizontal
        w.ue(15); // log2_max_mv_length_vertical
        w.ue(0); // max_num_reorder_frames
        w.ue(1); // max_dec_frame_buffering
        w.trailing_bits();
        w.buf
    }
}

fn pps() -> Vec<u8> {
    let mut w = BitWriter::default();
    w.ue(0); // pic_parameter_set_id
    w.ue(0); // seq_parameter_set_id
    w.u(1, 0); // entropy_coding_mode_flag: CAVLC
    w.u(1, 0); // bottom_field_pic_order_in_frame_present_flag
    w.ue(0); // num_slice_groups_minus1
    w.ue(0); // num_ref_idx_l0_default_active_minus1
    w.ue(0); // num_ref_idx_l1_default_active_minus1
    w.u(1, 0); // weighted_pred_flag
    w.u(2, 0); // weighted_bipred_idc
    w.se(0); // pic_init_qp_minus26
    w.se(0); // pic_init_qs_minus26
    w.se(0); // chroma_qp_index_offset
    w.u(1, 1); // deblocking_filter_control_present_flag
    w.u(1, 0); // constrained_intra_pred_flag
    w.u(1, 0); // redundant_pic_cnt_present_flag
    w.trailing_bits();
    w.buf
}

/// The raw samples of one macroblock: a tile in `COLOURS[colour]` with a grey
/// right column and bottom row, or all grey for `u8::MAX` (erasing a tile).
fn write_pcm(w: &mut BitWriter, colour: u8) {
    let (y, cb, cr) = COLOURS.get(colour as usize).copied().unwrap_or((GREY, GREY, GREY));
    w.align_zero(); // pcm_alignment_zero_bit
    let edge = |i: usize, n: usize| i % n == n - 1 || i / n == n - 1;
    for i in 0..256 {
        w.byte(if edge(i, 16) { GREY } else { y });
    }
    for plane in [cb, cr] {
        for i in 0..64 {
            w.byte(if edge(i, 8) { GREY } else { plane });
        }
    }
}

/// The lowest level whose frame size and macroblock rate fit (Table A-1).
fn level_for(frame_mbs: usize, fps: u32) -> u8 {
    const LEVELS: [(u8, u64, u64); 12] = [
        (30, 1_620, 40_500),
        (31, 3_600, 108_000),
        (32, 5_120, 216_000),
        (40, 8_192, 245_760),
        (41, 8_192, 245_760),
        (42, 8_704, 522_240),
        (50, 22_080, 589_824),
        (51, 36_864, 983_040),
        (52, 36_864, 2_073_600),
        (60, 139_264, 4_177_920),
        (61, 139_264, 8_355_840),
        (62, 139_264, 16_711_680),
    ];
    let fs = frame_mbs as u64;
    LEVELS
        .iter()
        .find(|(_, max_fs, max_mbps)| fs <= *max_fs && fs * u64::from(fps) <= *max_mbps)
        .map_or(62, |l| l.0)
}

/// Start code, NAL header, then the RBSP with emulation prevention: a 0x03
/// after any two zero bytes that would otherwise be followed by 0x00-0x03.
fn write_nal(out: &mut Vec<u8>, ref_idc: u8, nal_type: u8, rbsp: &[u8]) {
    out.extend_from_slice(&[0, 0, 0, 1, (ref_idc << 5) | nal_type]);
    let mut zeros = 0;
    for &b in rbsp {
        if zeros >= 2 && b <= 3 {
            out.push(3);
            zeros = 0;
        }
        out.push(b);
        zeros = if b == 0 { zeros + 1 } else { 0 };
    }
}

#[derive(Default)]
struct BitWriter {
    buf: Vec<u8>,
    cur: u8,
    bits: u8,
}

impl BitWriter {
    fn u(&mut self, n: u32, v: u32) {
        for i in (0..n).rev() {
            self.cur = (self.cur << 1) | ((v >> i) & 1) as u8;
            self.bits += 1;
            if self.bits == 8 {
                self.buf.push(self.cur);
                self.cur = 0;
                self.bits = 0;
            }
        }
    }

    /// Unsigned Exp-Golomb.
    fn ue(&mut self, v: u32) {
        let x = u64::from(v) + 1;
        let len = 64 - x.leading_zeros();
        self.u(len - 1, 0);
        for i in (0..len).rev() {
            self.u(1, ((x >> i) & 1) as u32);
        }
    }

    /// Signed Exp-Golomb.
    fn se(&mut self, v: i32) {
        let k = if v > 0 { 2 * v as i64 - 1 } else { -2 * v as i64 };
        self.ue(k as u32);
    }

    fn align_zero(&mut self) {
        while self.bits != 0 {
            self.u(1, 0);
        }
    }

    fn byte(&mut self, b: u8) {
        debug_assert_eq!(self.bits, 0);
        self.buf.push(b);
    }

    fn trailing_bits(&mut self) {
        self.u(1, 1);
        self.align_zero();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// NAL unit types, in order, from an Annex B buffer with 4-byte start codes.
    fn nal_types(data: &[u8]) -> Vec<u8> {
        let mut types = Vec::new();
        let mut i = 0;
        while i + 4 < data.len() {
            if data[i..i + 4] == [0, 0, 0, 1] {
                types.push(data[i + 4] & 0x1f);
                i += 4;
            } else {
                i += 1;
            }
        }
        types
    }

    /// Undo emulation prevention and read bits back, to check what was written.
    struct BitReader {
        bytes: Vec<u8>,
        pos: usize,
    }

    impl BitReader {
        fn new(nal_payload: &[u8]) -> Self {
            let mut bytes = Vec::new();
            let mut zeros = 0;
            for &b in nal_payload {
                if zeros >= 2 && b == 3 {
                    zeros = 0;
                    continue;
                }
                bytes.push(b);
                zeros = if b == 0 { zeros + 1 } else { 0 };
            }
            Self { bytes, pos: 0 }
        }
        fn u(&mut self, n: u32) -> u32 {
            let mut v = 0;
            for _ in 0..n {
                let bit = (self.bytes[self.pos / 8] >> (7 - self.pos % 8)) & 1;
                v = (v << 1) | u32::from(bit);
                self.pos += 1;
            }
            v
        }
        fn ue(&mut self) -> u32 {
            let mut zeros = 0;
            while self.u(1) == 0 {
                zeros += 1;
            }
            ((1u64 << zeros) - 1 + u64::from(self.u(zeros))) as u32
        }
    }

    #[test]
    fn exp_golomb_round_trips() {
        let mut w = BitWriter::default();
        let values = [0u32, 1, 2, 3, 7, 25, 30, 255, 65_535, 1 << 20];
        for &v in &values {
            w.ue(v);
        }
        w.trailing_bits();
        let mut r = BitReader { bytes: w.buf, pos: 0 };
        for &v in &values {
            assert_eq!(r.ue(), v);
        }
    }

    #[test]
    fn signed_exp_golomb_maps_as_the_standard_says() {
        // se(v) codeNum: 0→0, 1→1, -1→2, 2→3, -2→4.
        for (v, code) in [(0, 0), (1, 1), (-1, 2), (2, 3), (-2, 4)] {
            let mut w = BitWriter::default();
            w.se(v);
            w.trailing_bits();
            assert_eq!(BitReader { bytes: w.buf, pos: 0 }.ue(), code);
        }
    }

    #[test]
    fn emulation_prevention_escapes_every_start_code_lookalike() {
        let mut out = Vec::new();
        write_nal(&mut out, 0, 1, &[0, 0, 0, 0, 0, 1, 0, 0, 2, 0, 0, 3, 0, 0, 4]);
        assert_eq!(&out[5..], &[0, 0, 3, 0, 0, 3, 0, 1, 0, 0, 3, 2, 0, 0, 3, 3, 0, 0, 4]);
        // And nothing after the start code looks like one.
        assert!(!out[4..].windows(3).any(|w| w == [0, 0, 1] || w == [0, 0, 0]));
    }

    #[test]
    fn the_first_frame_is_sps_pps_idr_and_later_ones_are_p() {
        let mut p = TestPattern::new(1920, 1080, 60);
        let first = p.next_frame();
        assert!(first.idr);
        assert_eq!(nal_types(&first.data), vec![7, 8, 5]);
        let second = p.next_frame();
        assert!(!second.idr);
        assert_eq!(nal_types(&second.data), vec![1]);
    }

    #[test]
    fn a_requested_idr_is_the_very_next_frame() {
        let mut p = TestPattern::new(1280, 720, 60);
        for _ in 0..10 {
            p.next_frame();
        }
        p.request_idr();
        assert!(p.next_frame().idr);
        assert!(!p.next_frame().idr);
    }

    #[test]
    fn sps_describes_the_coded_size_and_the_crop() {
        // 1080 is not a multiple of 16: 68 macroblock rows, 8 rows cropped.
        let p = TestPattern::new(1920, 1080, 60);
        let mut r = BitReader::new(&p.sps());
        assert_eq!(r.u(8), 66);
        assert_eq!(r.u(8), 0b1100_0000);
        assert_eq!(r.u(8), 42, "1080p60 fits level 4.2");
        assert_eq!(r.ue(), 0);
        assert_eq!(r.ue(), FRAME_NUM_BITS - 4);
        assert_eq!(r.ue(), 2);
        assert_eq!(r.ue(), 1);
        assert_eq!(r.u(1), 0);
        assert_eq!(r.ue() + 1, 120, "width in macroblocks");
        assert_eq!(r.ue() + 1, 68, "height in macroblocks");
        assert_eq!(r.u(1), 1);
        assert_eq!(r.u(1), 1);
        assert_eq!(r.u(1), 1, "cropped");
        assert_eq!((r.ue(), r.ue(), r.ue(), r.ue()), (0, 0, 0, 4), "8 rows = 4 crop units");
    }

    #[test]
    fn level_follows_size_and_rate() {
        assert_eq!(level_for(80 * 45, 60), 32); // 720p60
        assert_eq!(level_for(120 * 68, 120), 51); // 1080p120
        assert_eq!(level_for(240 * 135, 60), 52); // 4K60
        assert_eq!(level_for(240 * 135, 120), 60); // 4K120
    }

    /// A P-frame's slice header carries the frame number, which counts up from
    /// the IDR's 0 and restarts at every IDR.
    #[test]
    fn frame_num_counts_from_each_idr() {
        let mut p = TestPattern::new(640, 480, 60);
        let frame_num_of = |f: &EncodedFrame| {
            let mut r = BitReader::new(&f.data[5..]);
            r.ue(); // first_mb_in_slice
            r.ue(); // slice_type
            r.ue(); // pps id
            r.u(FRAME_NUM_BITS)
        };
        p.next_frame();
        assert_eq!(frame_num_of(&p.next_frame()), 1);
        assert_eq!(frame_num_of(&p.next_frame()), 2);
        p.request_idr();
        p.next_frame();
        assert_eq!(frame_num_of(&p.next_frame()), 1);
    }

    #[test]
    fn a_still_frame_is_tiny_and_a_moving_one_carries_only_what_changed() {
        // move_every = 60 / 20 = 3: frames 1 and 2 are still, frame 3 moves.
        let mut p = TestPattern::new(1920, 1080, 60);
        let idr = p.next_frame();
        let still = p.next_frame();
        assert!(still.data.len() < 16, "an all-skip frame is a few bytes, got {}", still.data.len());
        let moved = p.next_frame();
        // One column of tiles drawn, one erased: 2 × size macroblocks of 384 bytes.
        let pcm = 2 * p.size * 384;
        assert!(moved.data.len() > pcm && moved.data.len() < pcm + 256, "{}", moved.data.len());
        assert!(idr.data.len() > moved.data.len());
    }

    #[test]
    fn the_block_bounces_and_changes_colour() {
        let mut p = TestPattern::new(320, 240, 20); // a move every frame
        let mut colours = std::collections::BTreeSet::new();
        let mut x_seen_at_end = false;
        for _ in 0..200 {
            p.next_frame();
            colours.insert(p.colour);
            assert!(p.x + p.size <= p.mbw);
            x_seen_at_end |= p.x + p.size == p.mbw;
        }
        assert!(x_seen_at_end);
        assert!(colours.len() > 2);
    }

    #[test]
    fn tiny_and_odd_sizes_still_encode() {
        for (w, h) in [(16, 16), (17, 9), (1366, 768), (3840, 2160)] {
            let mut p = TestPattern::new(w, h, 60);
            assert!(p.next_frame().idr);
            for _ in 0..5 {
                p.next_frame();
            }
        }
    }
}
