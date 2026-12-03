use std::{io::Write, path::Path, time::SystemTime};

use flate2::{Compression, write::DeflateEncoder};

pub struct ZipEntry {
    pub name: String,
    pub data: Vec<u8>,
}

#[cfg(unix)]
fn local_offset_seconds(time: SystemTime) -> i64 {
    let seconds = time
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs());
    let Ok(seconds) = libc::time_t::try_from(seconds) else {
        return 0;
    };
    // SAFETY: an all-zero `tm` is a valid value and `localtime_r` only writes through the pointer it is given.
    let mut local: libc::tm = unsafe { std::mem::zeroed() };
    // SAFETY: both pointers refer to live locals for the duration of the call.
    let converted = unsafe { libc::localtime_r(&seconds, &mut local) };
    if converted.is_null() {
        0
    } else {
        let offset: i64 = local.tm_gmtoff;
        offset
    }
}

#[cfg(not(unix))]
fn local_offset_seconds(_time: SystemTime) -> i64 {
    0
}

/// Local calendar time stored in the ZIP headers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ZipTimestamp {
    pub year: u32,
    pub month: u32,
    pub day: u32,
    pub hour: u32,
    pub minute: u32,
    pub second: u32,
}

impl ZipTimestamp {
    pub fn from_system_time(time: SystemTime) -> Self {
        Self::from_system_time_with_offset(time, local_offset_seconds(time))
    }

    pub fn from_system_time_with_offset(time: SystemTime, offset_seconds: i64) -> Self {
        let utc_seconds = time
            .duration_since(SystemTime::UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_secs());
        let seconds =
            u64::try_from(i64::try_from(utc_seconds).unwrap_or(0) + offset_seconds).unwrap_or(0);
        let days = i64::try_from(seconds / 86_400).unwrap_or(0);
        let rest = seconds % 86_400;
        let shifted = days + 719_468;
        let era = shifted.div_euclid(146_097);
        let day_of_era = shifted.rem_euclid(146_097);
        let year_of_era =
            (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
        let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
        let month_index = (5 * day_of_year + 2) / 153;
        let day = day_of_year - (153 * month_index + 2) / 5 + 1;
        let month = if month_index < 10 {
            month_index + 3
        } else {
            month_index - 9
        };
        let year = year_of_era + era * 400 + i64::from(month <= 2);
        Self {
            year: u32::try_from(year).unwrap_or(1980),
            month: u32::try_from(month).unwrap_or(1),
            day: u32::try_from(day).unwrap_or(1),
            hour: u32::try_from(rest / 3600).unwrap_or(0),
            minute: u32::try_from(rest % 3600 / 60).unwrap_or(0),
            second: u32::try_from(rest % 60).unwrap_or(0),
        }
    }

    fn dos(self) -> (u16, u16) {
        let time = (self.hour << 11) | (self.minute << 5) | (self.second >> 1);
        let day = ((self.year.max(1980) - 1980) << 9) | (self.month << 5) | self.day;
        (time as u16, day as u16)
    }
}

fn push_u16(buffer: &mut Vec<u8>, value: u16) {
    buffer.extend_from_slice(&value.to_le_bytes());
}

fn push_u32(buffer: &mut Vec<u8>, value: u32) {
    buffer.extend_from_slice(&value.to_le_bytes());
}

/// Create the small, classic ZIP archives used by bug reports.
pub fn create_zip_archive(entries: &[ZipEntry], now: ZipTimestamp) -> std::io::Result<Vec<u8>> {
    let (time, day) = now.dos();
    let mut files: Vec<u8> = Vec::new();
    let mut directory: Vec<u8> = Vec::new();
    let mut offset: u32 = 0;
    for entry in entries {
        let name = entry.name.as_bytes();
        let mut encoder = DeflateEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(&entry.data)?;
        let compressed = encoder.finish()?;
        let checksum = crc32fast::hash(&entry.data);
        let compressed_len = u32::try_from(compressed.len()).map_err(std::io::Error::other)?;
        let data_len = u32::try_from(entry.data.len()).map_err(std::io::Error::other)?;
        let name_len = u16::try_from(name.len()).map_err(std::io::Error::other)?;

        let mut local = Vec::with_capacity(30);
        push_u32(&mut local, 0x0403_4b50);
        push_u16(&mut local, 20);
        push_u16(&mut local, 0x0800);
        push_u16(&mut local, 8);
        push_u16(&mut local, time);
        push_u16(&mut local, day);
        push_u32(&mut local, checksum);
        push_u32(&mut local, compressed_len);
        push_u32(&mut local, data_len);
        push_u16(&mut local, name_len);
        push_u16(&mut local, 0);

        let mut central = Vec::with_capacity(46);
        push_u32(&mut central, 0x0201_4b50);
        push_u16(&mut central, 20);
        push_u16(&mut central, 20);
        push_u16(&mut central, 0x0800);
        push_u16(&mut central, 8);
        push_u16(&mut central, time);
        push_u16(&mut central, day);
        push_u32(&mut central, checksum);
        push_u32(&mut central, compressed_len);
        push_u32(&mut central, data_len);
        push_u16(&mut central, name_len);
        central.extend_from_slice(&[0; 12]);
        push_u32(&mut central, offset);

        offset += u32::try_from(local.len() + name.len() + compressed.len())
            .map_err(std::io::Error::other)?;
        files.extend_from_slice(&local);
        files.extend_from_slice(name);
        files.extend_from_slice(&compressed);
        directory.extend_from_slice(&central);
        directory.extend_from_slice(name);
    }
    let entry_count = u16::try_from(entries.len()).map_err(std::io::Error::other)?;
    let mut end = Vec::with_capacity(22);
    push_u32(&mut end, 0x0605_4b50);
    push_u32(&mut end, 0);
    push_u16(&mut end, entry_count);
    push_u16(&mut end, entry_count);
    push_u32(
        &mut end,
        u32::try_from(directory.len()).map_err(std::io::Error::other)?,
    );
    push_u32(&mut end, offset);
    push_u16(&mut end, 0);
    let mut archive = files;
    archive.extend_from_slice(&directory);
    archive.extend_from_slice(&end);
    Ok(archive)
}

pub async fn write_zip_archive(file_path: &Path, entries: &[ZipEntry]) -> std::io::Result<()> {
    let archive = create_zip_archive(entries, ZipTimestamp::from_system_time(SystemTime::now()))?;
    tokio::fs::write(file_path, archive).await
}
