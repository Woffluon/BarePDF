use std::io::Write;

pub(crate) const MAX_DEFLATE_BLOCK: usize = 65535;

const CRC32_TABLE: [u32; 256] = {
    let mut table = [0_u32; 256];
    let mut i = 0_u32;
    while i < 256 {
        let mut crc = i;
        let mut bit = 0;
        while bit < 8 {
            crc = if (crc & 1) != 0 {
                (crc >> 1) ^ 0xEDB8_8320
            } else {
                crc >> 1
            };
            bit += 1;
        }
        table[i as usize] = crc;
        i += 1;
    }
    table
};

pub(crate) struct StreamingCrc32(u32);

impl StreamingCrc32 {
    pub(crate) const fn new() -> Self {
        Self(0xFFFF_FFFF)
    }

    pub(crate) fn update(&mut self, data: &[u8]) {
        let mut crc = self.0;
        for &byte in data {
            let idx = ((crc ^ u32::from(byte)) & 0xFF) as usize;
            crc = (crc >> 8) ^ CRC32_TABLE[idx];
        }
        self.0 = crc;
    }

    pub(crate) const fn finalize(self) -> u32 {
        !self.0
    }
}

pub(crate) struct StreamingAdler32 {
    s1: u32,
    s2: u32,
}

impl StreamingAdler32 {
    pub(crate) const fn new() -> Self {
        Self { s1: 1, s2: 0 }
    }

    pub(crate) fn update(&mut self, data: &[u8]) {
        const MOD_ADLER: u32 = 65521;
        const NMAX: usize = 5552;
        for chunk in data.chunks(NMAX) {
            for &byte in chunk {
                self.s1 += u32::from(byte);
                self.s2 += self.s1;
            }
            self.s1 %= MOD_ADLER;
            self.s2 %= MOD_ADLER;
        }
    }

    pub(crate) const fn finalize(self) -> u32 {
        (self.s2 << 16) | self.s1
    }
}

pub(crate) fn write_streamed_chunk<W: Write>(
    writer: &mut W,
    chunk_type: [u8; 4],
    data: &[u8],
) -> std::io::Result<()> {
    let len = u32::try_from(data.len())
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidInput, "PNG chunk overflow"))?;
    let mut crc = StreamingCrc32::new();
    crc.update(&chunk_type);
    crc.update(data);
    writer.write_all(&len.to_be_bytes())?;
    writer.write_all(&chunk_type)?;
    writer.write_all(data)?;
    writer.write_all(&crc.finalize().to_be_bytes())
}

pub(crate) fn flush_deflate_block<W: Write>(
    buf: &mut Vec<u8>,
    is_last: bool,
    writer: &mut W,
    crc: &mut StreamingCrc32,
    idat_len: &mut u64,
) -> std::io::Result<()> {
    if buf.is_empty() {
        return Ok(());
    }
    let len_u16 = u16::try_from(buf.len()).map_err(|_| {
        std::io::Error::new(std::io::ErrorKind::InvalidInput, "DEFLATE block overflow")
    })?;
    let nlen_u16 = !len_u16;
    let hdr = [
        u8::from(is_last),
        len_u16.to_le_bytes()[0],
        len_u16.to_le_bytes()[1],
        nlen_u16.to_le_bytes()[0],
        nlen_u16.to_le_bytes()[1],
    ];
    writer.write_all(&hdr)?;
    writer.write_all(buf)?;
    crc.update(&hdr);
    crc.update(buf);
    let written_len = u64::try_from(buf.len()).map_err(|_| {
        std::io::Error::new(std::io::ErrorKind::InvalidInput, "DEFLATE length overflow")
    })?;
    *idat_len = idat_len.saturating_add(5).saturating_add(written_len);
    buf.clear();
    Ok(())
}
