//! Exact DualSense Bluetooth Microphone Protocol (verified from ZerkSense5, MIT).
//! - HID: VID 0x054C, PID 0x0CE6 (DualSense) / 0x0DF2 (DualSense Edge), InputReportByteLength == 78
//! - Output CRC-32: IEEE 0xEDB88320 seeded with 0xEADA2D49 (BT HIDP 0xA2 header), LE in final 4 bytes
//! - Audio config (0x32, 142B): pkt[2]=0x90, pkt[3]=0x3F, state[0]|=0xC0, state[6]=vol, state[7]=(sel&3)|0x08
//! - Mic stream toggle (0x32, 142B): pkt[2]=0x91, pkt[3]=0x01, pkt[4]=0x03 (enable) / 0x02 (disable)
//! - Input (0x31, 78B): (buf[1] & 0x02) != 0 -> 71B Opus @ buf[3..74]; else status @ buf[55]

use crate::config::DsMicInputSource;

pub const SONY_VID: u16 = 0x054C;
pub const PID_DUALSENSE: u16 = 0x0CE6;
pub const PID_DUALSENSE_EDGE: u16 = 0x0DF2;

pub const BT_INPUT_REPORT_LEN: u16 = 78;
pub const BT_AUDIO_REPORT_LEN: usize = 142;
pub const BT_CRC_SEED: u32 = 0xEADA_2D49;

pub const OPUS_SAMPLE_RATE: u32 = 48_000;
pub const OPUS_CHANNELS: u16 = 1;
pub const OPUS_FRAME_SAMPLES: usize = 480; // 10 ms @ 48 kHz
pub const OPUS_PACKET_BYTES: usize = 71;

/// Standard IEEE CRC-32 (0xEDB88320) seeded with `0xEADA2D49` (BT HIDP 0xA2 output header).
pub fn crc32_bt_output(data: &[u8]) -> u32 {
    let mut crc = !BT_CRC_SEED;
    for &b in data {
        crc ^= b as u32;
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

/// Writes the 4-bit sequence counter into `pkt[1]` upper nibble and stamps the little-endian
/// BT CRC-32 over `pkt[..crc_len - 4]` into `pkt[crc_len - 4..crc_len]`.
pub fn stamp_bt_crc32_and_seq(pkt: &mut [u8], crc_len: usize, seq: u8) {
    debug_assert!(crc_len >= 8 && pkt.len() >= crc_len);
    pkt[1] = (pkt[1] & 0x0F) | ((seq & 0x0F) << 4);
    let crc = crc32_bt_output(&pkt[..crc_len - 4]);
    pkt[crc_len - 4..crc_len].copy_from_slice(&crc.to_le_bytes());
}

/// Builds the 142-byte `0x32` audio configuration report (`0x90`, `0x3F`), zero-padded to
/// `out_len` after computing the CRC-32 over the 142-byte packet.
pub fn build_audio_config_report(
    seq: u8,
    mic_volume_pct: u8,
    mic_select: DsMicInputSource,
    noise_cancellation: bool,
    out_len: usize,
) -> Vec<u8> {
    let total_len = out_len.max(BT_AUDIO_REPORT_LEN);
    let mut pkt = vec![0u8; total_len];
    pkt[0] = 0x32;
    pkt[2] = 0x90;
    pkt[3] = 0x3F;

    let state = &mut pkt[4..67];
    state[0] |= 0xC0; // AllowMicVolume (bit 6) + AllowAudioControl (bit 7)
    state[6] = mic_volume_pct.min(100); // 0x00..=0x64
    state[7] = (mic_select as u8 & 0x03) | if noise_cancellation { 0x08 } else { 0x00 };

    stamp_bt_crc32_and_seq(&mut pkt, BT_AUDIO_REPORT_LEN, seq);
    pkt
}

/// Builds the 142-byte `0x32` Bluetooth mic stream toggle report (`0x91`, `0x01`, `0x03`/`0x02`),
/// zero-padded to `out_len` after computing the CRC-32 over the 142-byte packet.
pub fn build_mic_stream_toggle_report(seq: u8, enable: bool, out_len: usize) -> Vec<u8> {
    let total_len = out_len.max(BT_AUDIO_REPORT_LEN);
    let mut pkt = vec![0u8; total_len];
    pkt[0] = 0x32;
    pkt[2] = 0x91; // 0x11 | 0x80
    pkt[3] = 0x01;
    pkt[4] = if enable { 0x03 } else { 0x02 };

    stamp_bt_crc32_and_seq(&mut pkt, BT_AUDIO_REPORT_LEN, seq);
    pkt
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ParsedBtInput<'a> {
    MicOpus(&'a [u8]),
    Status {
        headphones: bool,
        headset_mic: bool,
        mic_muted: bool,
    },
    Other,
}

/// Splits incoming `0x31` 78-byte Bluetooth DualSense reports into 71-byte Opus mic frames
/// or gamepad status flags (`buf[55]`).
pub fn parse_bt_input(buf: &[u8]) -> ParsedBtInput<'_> {
    if buf.len() < BT_INPUT_REPORT_LEN as usize || buf[0] != 0x31 {
        return ParsedBtInput::Other;
    }
    if (buf[1] & 0x02) != 0 {
        ParsedBtInput::MicOpus(&buf[3..3 + OPUS_PACKET_BYTES])
    } else {
        let jack = buf[55];
        ParsedBtInput::Status {
            headphones: (jack & 0x01) != 0,
            headset_mic: (jack & 0x02) != 0,
            mic_muted: (jack & 0x04) != 0,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn audio_config_and_toggle_packets_match_zerksense5_spec() {
        let cfg = build_audio_config_report(5, 85, DsMicInputSource::HeadsetMic, true, 142);
        assert_eq!(cfg.len(), 142);
        assert_eq!(cfg[0], 0x32);
        assert_eq!(cfg[1] >> 4, 5);
        assert_eq!(cfg[2], 0x90);
        assert_eq!(cfg[3], 0x3F);
        assert_eq!(cfg[4] & 0xC0, 0xC0);
        assert_eq!(cfg[10], 85);
        assert_eq!(cfg[11], 0x02 | 0x08);
        let expected_crc = crc32_bt_output(&cfg[..138]).to_le_bytes();
        assert_eq!(&cfg[138..142], &expected_crc);

        // Zero-padded output when OutputReportByteLength > 142 keeps CRC at 138..142
        let tog = build_mic_stream_toggle_report(0x0B, true, 256);
        assert_eq!(tog.len(), 256);
        assert_eq!(tog[0], 0x32);
        assert_eq!(tog[1] >> 4, 0x0B);
        assert_eq!(tog[2], 0x91);
        assert_eq!(tog[3], 0x01);
        assert_eq!(tog[4], 0x03);
        let tog_crc = crc32_bt_output(&tog[..138]).to_le_bytes();
        assert_eq!(&tog[138..142], &tog_crc);
        assert!(tog[142..].iter().all(|&b| b == 0));

        let dis = build_mic_stream_toggle_report(1, false, 142);
        assert_eq!(dis[4], 0x02);
    }

    #[test]
    fn incoming_0x31_splits_mic_opus_and_status_flags() {
        let mut mic_pkt = [0u8; 78];
        mic_pkt[0] = 0x31;
        mic_pkt[1] = 0x02;
        mic_pkt[3] = 0xAB;
        mic_pkt[73] = 0xCD;
        match parse_bt_input(&mic_pkt) {
            ParsedBtInput::MicOpus(opus) => {
                assert_eq!(opus.len(), 71);
                assert_eq!(opus[0], 0xAB);
                assert_eq!(opus[70], 0xCD);
            }
            other => panic!("expected MicOpus, got {other:?}"),
        }

        let mut st_pkt = [0u8; 78];
        st_pkt[0] = 0x31;
        st_pkt[1] = 0x00;
        st_pkt[55] = 0x01 | 0x02 | 0x04;
        assert_eq!(
            parse_bt_input(&st_pkt),
            ParsedBtInput::Status {
                headphones: true,
                headset_mic: true,
                mic_muted: true,
            }
        );
    }
}
