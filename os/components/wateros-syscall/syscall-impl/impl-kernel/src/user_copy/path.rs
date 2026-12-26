//! 有界读取 NUL 结尾的用户字符串。单次拷贝不经过下一页，终止符后的页无需可读。

use alloc::{string::String, vec::Vec};
use api_v0::ErrNo;
use mm::api::addr::PAGE_SIZE;

const PATH_COPY_CHUNK : usize = 64;

pub(super) fn copy_cstr_in_chunks(mut ptr : usize,
                                  max : usize,
                                  mut read : impl FnMut(&mut [u8], usize) -> Result<usize, ErrNo>)
                                  -> Result<String, ErrNo> {
    let mut raw = Vec::new();
    while raw.len() < max {
        let page_room = PAGE_SIZE - ptr % PAGE_SIZE;
        let len = (max - raw.len()).min(PATH_COPY_CHUNK)
                                   .min(page_room);
        let mut chunk = [0u8; PATH_COPY_CHUNK];
        let copied = read(&mut chunk[..len], ptr)?;
        if copied == 0 || copied > len {
            return Err(ErrNo::EFAULT);
        }
        let nul = chunk[..copied].iter()
                                 .position(|byte| *byte == 0);
        let data_len = nul.unwrap_or(copied);
        raw.try_reserve(data_len)
           .map_err(|_| ErrNo::ENOMEM)?;
        raw.extend_from_slice(&chunk[..data_len]);
        if nul.is_some() {
            return String::from_utf8(raw).map_err(|_| ErrNo::EINVAL);
        }
        ptr = ptr.checked_add(copied)
                 .ok_or(ErrNo::EFAULT)?;
    }
    Err(ErrNo::ENAMETOOLONG)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn slice_reader<'a>(base : usize,
                        data : &'a [u8],
                        calls : &'a mut usize)
                        -> impl FnMut(&mut [u8], usize) -> Result<usize, ErrNo> + 'a {
        move |dst, address| {
            *calls += 1;
            let offset = address.checked_sub(base)
                                .ok_or(ErrNo::EFAULT)?;
            let end = offset.checked_add(dst.len())
                            .ok_or(ErrNo::EFAULT)?;
            let source = data.get(offset..end)
                             .ok_or(ErrNo::EFAULT)?;
            dst.copy_from_slice(source);
            Ok(dst.len())
        }
    }

    #[test]
    fn chunked_cstr_reads_one_block_per_chunk() {
        let base = 0x1000;
        let mut data = [b'a'; PATH_COPY_CHUNK * 2 + 1];
        data[PATH_COPY_CHUNK * 2] = 0;
        let mut calls = 0;
        let value = copy_cstr_in_chunks(base,
                                        data.len(),
                                        slice_reader(base, &data, &mut calls)).unwrap();
        assert_eq!(value.len(), PATH_COPY_CHUNK * 2);
        assert_eq!(calls, 3);
    }

    #[test]
    fn chunked_cstr_stops_at_the_last_readable_byte() {
        let base = 0x2000 - 2;
        let data = [b'x', 0];
        let mut calls = 0;
        let value = copy_cstr_in_chunks(base,
                                        PATH_COPY_CHUNK,
                                        slice_reader(base, &data, &mut calls)).unwrap();
        assert_eq!(value, "x");
        assert_eq!(calls, 1);
    }

    #[test]
    fn chunked_cstr_rejects_missing_nul() {
        let base = 0x3000;
        let data = [b'x'; PATH_COPY_CHUNK];
        let mut calls = 0;
        assert_eq!(copy_cstr_in_chunks(base,
                                       data.len(),
                                       slice_reader(base, &data, &mut calls)),
                   Err(ErrNo::ENAMETOOLONG));
        assert_eq!(calls, 1);
    }

    #[test]
    fn chunked_cstr_rejects_invalid_utf8() {
        let base = 0x4000;
        let data = [0xFF, 0];
        let mut calls = 0;
        assert_eq!(copy_cstr_in_chunks(base,
                                       data.len(),
                                       slice_reader(base, &data, &mut calls)),
                   Err(ErrNo::EINVAL));
        assert_eq!(calls, 1);
    }

    #[test]
    fn short_reads_advance_without_fabricating_a_terminator() {
        let mut calls = 0;
        let value = copy_cstr_in_chunks(0x1000, 4, |buf, ptr| {
            calls += 1;
            buf[0] = if ptr == 0x1000 { b'a' } else { 0 };
            Ok(1)
        });
        assert_eq!(value.unwrap(), "a");
        assert_eq!(calls, 2);
        assert_eq!(copy_cstr_in_chunks(0x1000, 4, |_, _| Ok(0)),
                   Err(ErrNo::EFAULT));
    }
}
