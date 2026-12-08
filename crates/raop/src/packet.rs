//! RAOP packet formats.
//!
//! Wire layout as documented by pyatv (MIT) in
//! `pyatv/protocols/raop/packets.py`, which is the protocol reference this
//! crate follows:
//!
//! * audio: RTP header (proto/type/seqno, timestamp, ssrc) + raw samples
//! * sync: proto/type 0xD4, seqno 7, three 32-bit words
//! * timing: proto/type 0xD3, padding, then three NTP stamp pairs

/// Audio payload type for L16 PCM streams (RTP dynamic payload 96).
pub const RTP_AUDIO_TYPE: u8 = 0x60;
/// RTCP-ish "sync" packet type RAOP uses.
pub const RTP_SYNC_TYPE: u8 = 0xD4;
/// RAOP timing request/response packet type.
pub const RTP_TIMING_TYPE: u8 = 0xD3;

/// Frames per audio packet: the 352-sample contract from `audio-capture`.
pub const FRAMES_PER_PACKET: usize = 352;

/// NTP epoch offset (1900-01-01 → 1970-01-01) in seconds.
pub const NTP_EPOCH_OFFSET: u64 = 0x83AA_7E80;

/// Current time as a 64-bit NTP timestamp (seconds << 32 | fraction).
pub fn ntp_now() -> u64 {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    let secs = now.as_secs() + NTP_EPOCH_OFFSET;
    let frac = ((now.subsec_nanos() as u64) << 32) / 1_000_000_000;
    (secs << 32) | frac
}

pub fn ntp_parts(ntp: u64) -> (u32, u32) {
    ((ntp >> 32) as u32, (ntp & 0xFFFF_FFFF) as u32)
}

/// 12-byte RTP header for an audio packet.
pub fn audio_header(seqno: u16, timestamp: u32, ssrc: u32) -> [u8; 12] {
    let mut h = [0u8; 12];
    h[0] = 0x80;
    h[1] = RTP_AUDIO_TYPE;
    h[2..4].copy_from_slice(&seqno.to_be_bytes());
    h[4..8].copy_from_slice(&timestamp.to_be_bytes());
    h[8..12].copy_from_slice(&ssrc.to_be_bytes());
    h
}

/// 20-byte sync packet: `now_without_latency`, the NTP anchor for the
/// current position (sec/frac), then the RTP time it refers to.
pub fn sync_packet(first: bool, now_without_latency: u32, ntp_sec: u32, ntp_frac: u32, now: u32) -> [u8; 20] {
    let mut p = [0u8; 20];
    p[0] = if first { 0x90 } else { 0x80 };
    p[1] = RTP_SYNC_TYPE;
    p[2..4].copy_from_slice(&7u16.to_be_bytes());
    p[4..8].copy_from_slice(&now_without_latency.to_be_bytes());
    p[8..12].copy_from_slice(&ntp_sec.to_be_bytes());
    p[12..16].copy_from_slice(&ntp_frac.to_be_bytes());
    p[16..20].copy_from_slice(&now.to_be_bytes());
    p
}

/// Reply to a RAOP timing request: echo proto/type/seqno, put the
/// request's transmit stamp in `reftime` and our clock in recv/send.
pub fn timing_reply(request: &[u8], recv: (u32, u32), send: (u32, u32)) -> Option<[u8; 32]> {
    if request.len() < 32 {
        return None;
    }
    let mut p = [0u8; 32];
    p[0] = request[0];
    p[1] = RTP_TIMING_TYPE;
    p[2..4].copy_from_slice(&request[2..4]);
    // padding stays zero
    p[8..12].copy_from_slice(&request[24..28]); // reftime = request sendtime
    p[12..16].copy_from_slice(&request[28..32]);
    p[16..20].copy_from_slice(&recv.0.to_be_bytes());
    p[20..24].copy_from_slice(&recv.1.to_be_bytes());
    p[24..28].copy_from_slice(&send.0.to_be_bytes());
    p[28..32].copy_from_slice(&send.1.to_be_bytes());
    Some(p)
}

/// Convert interleaved f32 PCM to L16 big-endian bytes (RAOP's PCM format).
pub fn pcm_to_l16(samples: &[f32], out: &mut Vec<u8>) {
    out.reserve(samples.len() * 2);
    for s in samples {
        let v = (s.clamp(-1.0, 1.0) * 32767.0).round() as i16;
        out.extend_from_slice(&v.to_be_bytes());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn audio_header_is_twelve_bytes_of_rtp() {
        let h = audio_header(0x1234, 0xDEAD_BEEF, 0x0102_0304);
        assert_eq!(h[0], 0x80);
        assert_eq!(h[1], 0x60);
        assert_eq!(&h[2..4], &[0x12, 0x34]);
        assert_eq!(&h[4..8], &[0xDE, 0xAD, 0xBE, 0xEF]);
        assert_eq!(&h[8..12], &[1, 2, 3, 4]);
    }

    #[test]
    fn sync_packet_layout() {
        let p = sync_packet(true, 100, 0xAAAA_AAAA, 0xBBBB_BBBB, 200);
        assert_eq!(p[0], 0x90);
        assert_eq!(p[1], 0xD4);
        assert_eq!(&p[2..4], &7u16.to_be_bytes());
        assert_eq!(&p[4..8], &100u32.to_be_bytes());
        assert_eq!(&p[16..20], &200u32.to_be_bytes());
        assert_eq!(sync_packet(false, 0, 0, 0, 0)[0], 0x80);
    }

    #[test]
    fn timing_reply_echoes_origin_and_stamps_now() {
        let mut req = [0u8; 32];
        req[0] = 0x80;
        req[1] = RTP_TIMING_TYPE;
        req[2..4].copy_from_slice(&9u16.to_be_bytes());
        req[24..28].copy_from_slice(&11u32.to_be_bytes());
        req[28..32].copy_from_slice(&22u32.to_be_bytes());

        let r = timing_reply(&req, (33, 44), (55, 66)).expect("reply");
        assert_eq!(r[0], 0x80);
        assert_eq!(r[1], RTP_TIMING_TYPE);
        assert_eq!(&r[2..4], &9u16.to_be_bytes());
        assert_eq!(&r[8..12], &11u32.to_be_bytes());
        assert_eq!(&r[12..16], &22u32.to_be_bytes());
        assert_eq!(&r[16..20], &33u32.to_be_bytes());
        assert_eq!(&r[28..32], &66u32.to_be_bytes());
        assert!(timing_reply(&[0u8; 8], (0, 0), (0, 0)).is_none());
    }

    #[test]
    fn l16_is_big_endian_and_clamped() {
        let mut out = Vec::new();
        pcm_to_l16(&[0.5, -0.5, 2.0, -2.0], &mut out);
        assert_eq!(out.len(), 8);
        assert_eq!(&out[0..2], &16384i16.to_be_bytes());
        assert_eq!(&out[2..4], &(-16384i16).to_be_bytes());
        assert_eq!(&out[4..6], &i16::MAX.to_be_bytes());
        assert_eq!(&out[6..8], &(-32767i16).to_be_bytes());
    }

    #[test]
    fn ntp_now_is_sane() {
        let (sec, frac) = ntp_parts(ntp_now());
        // 2026-ish, after the NTP epoch offset is applied.
        assert!(sec > 3_900_000_000, "sec={sec}");
        assert!(frac < u32::MAX);
    }
}
