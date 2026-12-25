use std::io;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct JournalInfo {
    pub journal_id: u64,
    pub first_usn: i64,
    pub next_usn: i64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct UsnEvent {
    pub file_reference: u64,
    pub parent_reference: u64,
    pub usn: i64,
    pub reason: u32,
    pub attributes: u32,
    pub name: String,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct UsnBatch {
    pub next_usn: i64,
    pub events: Vec<UsnEvent>,
}

pub(super) fn checkpoint_is_contiguous(
    saved_journal_id: u64,
    checkpoint: i64,
    current: &JournalInfo,
) -> bool {
    saved_journal_id == current.journal_id
        && checkpoint >= current.first_usn
        && checkpoint <= current.next_usn
}

pub(super) fn decode_batch(bytes: &[u8]) -> Result<UsnBatch, String> {
    if bytes.len() < 8 {
        return Err("USN response did not contain a continuation USN.".into());
    }

    let next_usn = i64::from_le_bytes(bytes[..8].try_into().expect("fixed-width slice"));
    let mut offset = 8usize;
    let mut events = Vec::new();
    while offset < bytes.len() {
        let remaining = bytes.len() - offset;
        if remaining < 8 {
            if bytes[offset..].iter().all(|byte| *byte == 0) {
                break;
            }
            return Err("USN response ended in a partial record header.".into());
        }

        let record_length = read_u32(bytes, offset)? as usize;
        let major_version = read_u16(bytes, offset + 4)?;
        if record_length < 60 || record_length > remaining {
            return Err("USN response contained an invalid record length.".into());
        }
        if major_version != 2 {
            return Err(format!(
                "USN record version {major_version} is not supported."
            ));
        }

        let filename_length = read_u16(bytes, offset + 56)? as usize;
        let filename_offset = read_u16(bytes, offset + 58)? as usize;
        let filename_end = filename_offset
            .checked_add(filename_length)
            .ok_or("USN filename range overflowed.")?;
        if filename_length % 2 != 0 || filename_offset < 60 || filename_end > record_length {
            return Err("USN response contained an invalid filename range.".into());
        }

        let name_units: Vec<u16> = bytes[offset + filename_offset..offset + filename_end]
            .chunks_exact(2)
            .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
            .collect();
        let name = String::from_utf16(&name_units)
            .map_err(|_| "USN response contained an invalid UTF-16 filename.")?;
        if name.is_empty() || name.contains(['\\', '/', '\0']) {
            return Err("USN response contained an invalid filename.".into());
        }

        events.push(UsnEvent {
            file_reference: read_u64(bytes, offset + 8)?,
            parent_reference: read_u64(bytes, offset + 16)?,
            usn: read_i64(bytes, offset + 24)?,
            reason: read_u32(bytes, offset + 40)?,
            attributes: read_u32(bytes, offset + 52)?,
            name,
        });
        offset += record_length;
    }

    Ok(UsnBatch { next_usn, events })
}

fn read_u16(bytes: &[u8], offset: usize) -> Result<u16, String> {
    let slice = bytes
        .get(offset..offset + 2)
        .ok_or("USN response ended in a partial field.")?;
    Ok(u16::from_le_bytes(
        slice.try_into().expect("fixed-width slice"),
    ))
}

fn read_u32(bytes: &[u8], offset: usize) -> Result<u32, String> {
    let slice = bytes
        .get(offset..offset + 4)
        .ok_or("USN response ended in a partial field.")?;
    Ok(u32::from_le_bytes(
        slice.try_into().expect("fixed-width slice"),
    ))
}

fn read_u64(bytes: &[u8], offset: usize) -> Result<u64, String> {
    let slice = bytes
        .get(offset..offset + 8)
        .ok_or("USN response ended in a partial field.")?;
    Ok(u64::from_le_bytes(
        slice.try_into().expect("fixed-width slice"),
    ))
}

fn read_i64(bytes: &[u8], offset: usize) -> Result<i64, String> {
    let slice = bytes
        .get(offset..offset + 8)
        .ok_or("USN response ended in a partial field.")?;
    Ok(i64::from_le_bytes(
        slice.try_into().expect("fixed-width slice"),
    ))
}

#[cfg(windows)]
pub(super) fn query_journal(volume_guid: &str) -> io::Result<JournalInfo> {
    use std::ptr::{null, null_mut};
    use windows_sys::Win32::{
        Foundation::{CloseHandle, GENERIC_READ, INVALID_HANDLE_VALUE},
        Storage::FileSystem::{CreateFileW, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING},
        System::{
            IO::DeviceIoControl,
            Ioctl::{FSCTL_QUERY_USN_JOURNAL, USN_JOURNAL_DATA_V0},
        },
    };

    let path = device_path(volume_guid);
    let handle = unsafe {
        CreateFileW(
            path.as_ptr(),
            GENERIC_READ,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            null(),
            OPEN_EXISTING,
            0,
            null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        let error = io::Error::last_os_error();
        return Err(io::Error::new(
            error.kind(),
            format!("Could not open volume handle: {error}"),
        ));
    }

    let mut data = USN_JOURNAL_DATA_V0::default();
    let mut bytes_returned = 0u32;
    let success = unsafe {
        DeviceIoControl(
            handle,
            FSCTL_QUERY_USN_JOURNAL,
            null(),
            0,
            (&mut data as *mut USN_JOURNAL_DATA_V0).cast(),
            std::mem::size_of::<USN_JOURNAL_DATA_V0>() as u32,
            &mut bytes_returned,
            null_mut(),
        )
    };
    let error = (success == 0).then(io::Error::last_os_error);
    unsafe {
        CloseHandle(handle);
    }
    if let Some(error) = error {
        return Err(io::Error::new(
            error.kind(),
            format!("FSCTL_QUERY_USN_JOURNAL failed: {error}"),
        ));
    }
    if bytes_returned < std::mem::size_of::<USN_JOURNAL_DATA_V0>() as u32
        || data.UsnJournalID == 0
        || data.NextUsn < data.FirstUsn
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "USN Journal query returned invalid state.",
        ));
    }
    Ok(JournalInfo {
        journal_id: data.UsnJournalID,
        first_usn: data.FirstUsn.max(data.LowestValidUsn),
        next_usn: data.NextUsn,
    })
}

#[cfg(windows)]
pub(super) fn read_journal_batch(
    volume_guid: &str,
    start_usn: i64,
    journal_id: u64,
) -> io::Result<Vec<u8>> {
    use std::ptr::{null, null_mut};
    use windows_sys::Win32::{
        Foundation::{CloseHandle, GENERIC_READ, INVALID_HANDLE_VALUE},
        Storage::FileSystem::{CreateFileW, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING},
        System::{
            IO::DeviceIoControl,
            Ioctl::{FSCTL_READ_USN_JOURNAL, READ_USN_JOURNAL_DATA_V0},
        },
    };

    let path = device_path(volume_guid);
    let handle = unsafe {
        CreateFileW(
            path.as_ptr(),
            GENERIC_READ,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            null(),
            OPEN_EXISTING,
            0,
            null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        let error = io::Error::last_os_error();
        return Err(io::Error::new(
            error.kind(),
            format!("Could not open volume handle: {error}"),
        ));
    }

    let input = READ_USN_JOURNAL_DATA_V0 {
        StartUsn: start_usn,
        ReasonMask: u32::MAX,
        ReturnOnlyOnClose: 0,
        Timeout: 0,
        BytesToWaitFor: 0,
        UsnJournalID: journal_id,
    };
    let mut output = vec![0u8; 64 * 1024];
    let mut bytes_returned = 0u32;
    let success = unsafe {
        DeviceIoControl(
            handle,
            FSCTL_READ_USN_JOURNAL,
            (&input as *const READ_USN_JOURNAL_DATA_V0).cast(),
            std::mem::size_of::<READ_USN_JOURNAL_DATA_V0>() as u32,
            output.as_mut_ptr().cast(),
            output.len() as u32,
            &mut bytes_returned,
            null_mut(),
        )
    };
    let error = (success == 0).then(io::Error::last_os_error);
    unsafe {
        CloseHandle(handle);
    }
    if let Some(error) = error {
        return Err(io::Error::new(
            error.kind(),
            format!("FSCTL_READ_USN_JOURNAL failed: {error}"),
        ));
    }
    output.truncate(bytes_returned as usize);
    Ok(output)
}

#[cfg(windows)]
pub(super) fn file_reference(path: &std::path::Path) -> io::Result<u64> {
    use std::os::windows::ffi::OsStrExt;
    use std::ptr::null;
    use windows_sys::Win32::{
        Foundation::{CloseHandle, INVALID_HANDLE_VALUE},
        Storage::FileSystem::{
            BY_HANDLE_FILE_INFORMATION, CreateFileW, FILE_FLAG_BACKUP_SEMANTICS,
            FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ,
            FILE_SHARE_WRITE, GetFileInformationByHandle, OPEN_EXISTING,
        },
    };

    let path: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    let handle = unsafe {
        CreateFileW(
            path.as_ptr(),
            FILE_READ_ATTRIBUTES,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            null(),
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
            std::ptr::null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    let success = unsafe { GetFileInformationByHandle(handle, &mut info) };
    let error = (success == 0).then(io::Error::last_os_error);
    unsafe {
        CloseHandle(handle);
    }
    if let Some(error) = error {
        return Err(error);
    }
    Ok((u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow))
}

#[cfg(not(windows))]
pub(super) fn query_journal(_volume_guid: &str) -> io::Result<JournalInfo> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "USN Journal is only available on Windows.",
    ))
}

#[cfg(not(windows))]
pub(super) fn read_journal_batch(
    _volume_guid: &str,
    _start_usn: i64,
    _journal_id: u64,
) -> io::Result<Vec<u8>> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "USN Journal is only available on Windows.",
    ))
}

#[cfg(not(windows))]
pub(super) fn file_reference(_path: &std::path::Path) -> io::Result<u64> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "Windows file references are only available on Windows.",
    ))
}

#[cfg(windows)]
fn device_path(volume_guid: &str) -> Vec<u16> {
    let volume_name = volume_guid
        .strip_prefix(r"\\?\")
        .unwrap_or(volume_guid)
        .trim_end_matches(['\\', '/']);
    format!(r"\\.\{volume_name}")
        .encode_utf16()
        .chain([0])
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn synthetic_record(
        major_version: u16,
        file_reference: u64,
        parent_reference: u64,
        usn: i64,
        reason: u32,
        name: &str,
    ) -> Vec<u8> {
        let name: Vec<u16> = name.encode_utf16().collect();
        let record_length = 60 + name.len() * 2;
        let mut bytes = vec![0u8; record_length];
        bytes[0..4].copy_from_slice(&(record_length as u32).to_le_bytes());
        bytes[4..6].copy_from_slice(&major_version.to_le_bytes());
        bytes[8..16].copy_from_slice(&file_reference.to_le_bytes());
        bytes[16..24].copy_from_slice(&parent_reference.to_le_bytes());
        bytes[24..32].copy_from_slice(&usn.to_le_bytes());
        bytes[40..44].copy_from_slice(&reason.to_le_bytes());
        bytes[52..56].copy_from_slice(&0u32.to_le_bytes());
        bytes[56..58].copy_from_slice(&((name.len() * 2) as u16).to_le_bytes());
        bytes[58..60].copy_from_slice(&60u16.to_le_bytes());
        for (index, unit) in name.iter().enumerate() {
            bytes[60 + index * 2..62 + index * 2].copy_from_slice(&unit.to_le_bytes());
        }
        bytes
    }

    #[test]
    fn decodes_v2_records_and_continuation_usn() {
        let mut bytes = 125i64.to_le_bytes().to_vec();
        bytes.extend(synthetic_record(2, 45, 12, 120, 0x100, "created.txt"));

        let decoded = decode_batch(&bytes).expect("decode synthetic USN record");
        assert_eq!(decoded.next_usn, 125);
        assert_eq!(decoded.events.len(), 1);
        assert_eq!(decoded.events[0].file_reference, 45);
        assert_eq!(decoded.events[0].parent_reference, 12);
        assert_eq!(decoded.events[0].usn, 120);
        assert_eq!(decoded.events[0].name, "created.txt");
    }

    #[test]
    fn rejects_truncated_and_unsupported_records() {
        assert!(decode_batch(&[1, 2, 3]).is_err());
        let mut bytes = 2i64.to_le_bytes().to_vec();
        bytes.extend(synthetic_record(3, 1, 2, 3, 4, "name"));
        assert!(decode_batch(&bytes).unwrap_err().contains("version 3"));
    }

    #[test]
    fn validates_journal_identity_and_checkpoint_range() {
        let journal = JournalInfo {
            journal_id: 7,
            first_usn: 10,
            next_usn: 100,
        };
        assert!(checkpoint_is_contiguous(7, 10, &journal));
        assert!(checkpoint_is_contiguous(7, 100, &journal));
        assert!(!checkpoint_is_contiguous(8, 50, &journal));
        assert!(!checkpoint_is_contiguous(7, 9, &journal));
        assert!(!checkpoint_is_contiguous(7, 101, &journal));
    }
}
