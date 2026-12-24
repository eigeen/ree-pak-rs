use super::*;

pub(super) fn read(stream: &mut Stream<'_>, entry: &Entry, p: &ExportProgress) -> Option<f64> {
    let mut header = [0; 256];
    let bytes = &mut header[..entry.size.min(256) as usize];
    stream.at(entry.offset, p).ok()?;
    stream.read_exact(bytes).ok()?;
    parse(bytes)
}

fn parse(bytes: &[u8]) -> Option<f64> {
    if bytes.get(..4)? != b"RIFF" || bytes.get(8..12)? != b"WAVE" {
        return None;
    }
    let mut pos = 12;
    let mut fmt = None;
    let mut samples = None;
    loop {
        let tag = bytes.get(pos..pos + 4)?;
        let len = u32_at(bytes, pos + 4).ok()? as usize;
        pos += 8;
        match tag {
            b"fmt " => fmt = Some(bytes.get(pos..pos + len)?),
            b"fact" | b"vorb" if len >= 4 => samples = Some(u32_at(bytes, pos).ok()?),
            _ => {}
        }
        if let Some(f) = fmt {
            let word = |i| Some(u16::from_le_bytes(f.get(i..i + 2)?.try_into().ok()?) as u32);
            let codec = word(0)?;
            let rate = u32_at(f, 4).ok()?;
            if rate == 0 { return None; }
            // Modern Wwise embeds the Vorbis or Opus sample count in the format extension.
            if (codec == 0xffff && f.len() == 66) || (codec == 0x3041 && f.len() >= 36) {
                samples = Some(u32_at(f, 24).ok()?);
            }
            if samples.is_none() && tag == b"data" {
                let blocks = (len as u32).checked_div(word(12)?)?;
                samples = Some(match codec {
                    1 | 3 => blocks,
                    0x8311 => blocks.checked_mul(64)?,
                    2 | 0x11 => blocks.checked_mul(word(18)?)?,
                    _ => return None,
                });
            }
            if let Some(n) = samples {
                return (n > 0).then_some(f64::from(n) / f64::from(rate));
            }
        }
        pos += len + (len & 1);
    }
}

#[test]
fn dd2_wem_headers() {
    // ability_equip_m #4596652, ch220000_vo_dia_m.en #428497, ch252000_fx_m #286202409.
    let vorbis = include_bytes!("fixtures/vorbis.bin");
    assert_eq!(parse(vorbis), Some(51676.0 / 48000.0));
    assert_eq!(parse(include_bytes!("fixtures/opus.bin")), Some(35460.0 / 48000.0));
    assert_eq!(parse(include_bytes!("fixtures/adpcm.bin")), Some(210112.0 / 48000.0));
    assert_eq!(parse(&vorbis[..42]), None);
}
