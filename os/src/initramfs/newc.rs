//! Borrow names and payloads from one uncompressed, 4-byte aligned newc archive.
//! The image builder emits parents first, one regular file per inode, and a trailer.

#[derive(Debug, PartialEq)]
pub(crate) enum Error {
    Truncated,
    Header,
    Name,
    Unsupported,
    TrailingData,
}

#[derive(Debug, PartialEq)]
pub(crate) enum Contents<'a> {
    Directory,
    File(&'a [u8]),
    Symlink(&'a str),
}

#[derive(Debug, PartialEq)]
pub(crate) struct Entry<'a> {
    pub name : &'a str,
    pub mode : u32,
    pub contents : Contents<'a>,
}

fn hex(bytes : &[u8]) -> Result<u32, Error> {
    bytes.iter()
         .try_fold(0, |n, &b| {
             let digit = (b as char).to_digit(16)
                                    .ok_or(Error::Header)?;
             Ok((n << 4) | digit)
         })
}

fn text(bytes : &[u8]) -> Result<&str, Error> {
    if bytes.is_empty() || bytes.contains(&0) {
        return Err(Error::Name);
    }
    core::str::from_utf8(bytes).map_err(|_| Error::Name)
}

fn take<'a>(rest : &mut &'a [u8], n : usize) -> Result<&'a [u8], Error> {
    let (bytes, after) = rest.split_at_checked(n)
                             .ok_or(Error::Truncated)?;
    *rest = after;
    Ok(bytes)
}

pub(crate) fn next<'a>(rest : &mut &'a [u8]) -> Result<Option<Entry<'a>>, Error> {
    let header = take(rest, 110)?;
    if &header[..6] != b"070701" {
        return Err(Error::Header);
    }
    let mut fields = [0u32; 13];
    for (field, bytes) in fields.iter_mut()
                                .zip(header[6..].chunks_exact(8))
    {
        *field = hex(bytes)?;
    }
    let mode = fields[1];
    let size = fields[6] as usize;
    let namesize = fields[11] as usize;
    let name = text(take(rest, namesize)?.strip_suffix(&[0])
                                         .ok_or(Error::Name)?)?;
    take(rest,
         (110 + namesize).wrapping_neg() & 3)?;
    let data = take(rest, size)?;
    take(rest, size.wrapping_neg() & 3)?;
    if name == "TRAILER!!!" {
        if size != 0 ||
           rest.iter()
               .any(|&b| b != 0)
        {
            return Err(Error::TrailingData);
        }
        return Ok(None);
    }
    let name = name.strip_prefix("./")
                   .unwrap_or(name);
    let contents = match mode & 0o170000 {
        0o040000 if size == 0 => Contents::Directory,
        0o100000 if fields[4] == 1 => Contents::File(data),
        0o120000 => Contents::Symlink(text(data)?),
        _ => return Err(Error::Unsupported),
    };
    if !(name == "." && contents == Contents::Directory) &&
       name.split('/')
           .any(|s| matches!(s, "" | "." | ".."))
    {
        return Err(Error::Name);
    }
    Ok(Some(Entry { name,
                    mode : mode & 0o7777,
                    contents }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(name : &str, mode : u32, data : &[u8]) -> Vec<u8> {
        let mut out = b"070701".to_vec();
        for field in [1,
                      mode,
                      0,
                      0,
                      1,
                      0,
                      data.len() as u32,
                      0,
                      0,
                      0,
                      0,
                      name.len() as u32 + 1,
                      0]
        {
            out.extend_from_slice(format!("{field:08x}").as_bytes());
        }
        out.extend_from_slice(name.as_bytes());
        out.push(0);
        out.resize(out.len()
                      .next_multiple_of(4),
                   0);
        out.extend_from_slice(data);
        out.resize(out.len()
                      .next_multiple_of(4),
                   0);
        out
    }

    #[test]
    fn aligned_records() {
        let mut archive = record(".", 0o40755, b"");
        archive.extend(record("./init", 0o100755, b"abc"));
        archive.extend(record("sh", 0o120777, b"bin/busybox"));
        archive.extend(record("TRAILER!!!", 0, b""));
        let mut rest = archive.as_slice();
        assert_eq!(next(&mut rest).unwrap()
                                  .unwrap()
                                  .contents,
                   Contents::Directory);
        assert_eq!(next(&mut rest),
                   Ok(Some(Entry { name : "init",
                                   mode : 0o755,
                                   contents:
                                       Contents::File(b"abc") })));
        assert_eq!(next(&mut rest).unwrap()
                                  .unwrap()
                                  .contents,
                   Contents::Symlink("bin/busybox"));
        assert_eq!(next(&mut rest), Ok(None));
    }

    #[test]
    fn bad_records() {
        let file = record("init", 0o100755, b"abc");
        for end in 0..file.len() {
            assert!(next(&mut &file[..end]).is_err());
        }
        for name in ["/init",
                     "../init",
                     "a/../init",
                     "a//b",
                     "x\0y"]
        {
            assert_eq!(next(&mut &record(name, 0o100755, b"")[..]),
                       Err(Error::Name));
        }
        let mut trailer = record("TRAILER!!!", 0, b"");
        trailer.push(1);
        assert_eq!(next(&mut &trailer[..]),
                   Err(Error::TrailingData));
    }
}
