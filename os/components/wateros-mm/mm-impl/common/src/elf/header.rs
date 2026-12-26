//! ELF64 小端头部与 PT_LOAD 段解析。所有范围都先做整数溢出检查，避免在装页后才发现错误。

use api_v0::addr::PAGE_SIZE;
use api_v0::kernel_bringup::LoadElfError;
use api_v0::perm::PagePerm;
/// `PT_LOAD` 程序头类型（可装载段）。
pub const PT_LOAD : u32 = 1;

/// 从小端字节序读取 `u16`；范围越界或切片不足时返回 `None`，不会 panic。
#[inline]
pub fn rd_u16(s : &[u8], o : usize) -> Option<u16> {
    s.get(o..o.checked_add(2)?)?
     .try_into()
     .ok()
     .map(u16::from_le_bytes)
}

/// 从小端字节序读取 `u32`；范围越界或切片不足时返回 `None`，不会 panic。
#[inline]
pub fn rd_u32(s : &[u8], o : usize) -> Option<u32> {
    s.get(o..o.checked_add(4)?)?
     .try_into()
     .ok()
     .map(u32::from_le_bytes)
}

/// 从小端字节序读取 `u64`；范围越界或切片不足时返回 `None`，不会 panic。
#[inline]
pub fn rd_u64(s : &[u8], o : usize) -> Option<u64> {
    s.get(o..o.checked_add(8)?)?
     .try_into()
     .ok()
     .map(u64::from_le_bytes)
}

fn perm_from_pf(p_flags : u32) -> PagePerm {
    let mut p = PagePerm::U;
    if p_flags & 4 != 0 {
        p |= PagePerm::R;
    }
    if p_flags & 2 != 0 {
        p |= PagePerm::W;
    }
    if p_flags & 1 != 0 {
        p |= PagePerm::X;
    }
    if p == PagePerm::U {
        p |= PagePerm::R;
    }
    p
}


const ET_EXEC : u16 = 2;
const ET_DYN : u16 = 3;
const USER_PIE_BASE : usize = 0x0040_0000;

fn executable_load_bias(e_type : u16) -> Result<usize, LoadElfError> {
    match e_type {
        ET_EXEC => Ok(0),
        ET_DYN => Ok(USER_PIE_BASE),
        _ => Err(LoadElfError::Parse),
    }
}


/// 主程序按 ELF 类型决定偏移，内存镜像保持原 VA，解释器固定装入独立区域。
#[derive(Clone, Copy)]
pub(super) enum Role {
    Program,
    Static,
    Interpreter,
}

pub(super) struct Header {
    pub entry : usize,
    pub phoff : usize,
    pub phentsize : usize,
    pub phnum : usize,
    pub bias : usize,
}

impl Header {
    pub fn parse(bytes : &[u8], machine : u16, role : Role) -> Result<Self, LoadElfError> {
        if bytes.len() < 64 {
            return Err(LoadElfError::TooSmall);
        }
        if &bytes[..4] != b"\x7FELF" {
            return Err(LoadElfError::BadMagic);
        }
        if bytes[4] != 2 {
            return Err(LoadElfError::BadClass);
        }
        if bytes[5] != 1 {
            return Err(LoadElfError::BadEndian);
        }
        if rd_u16(bytes, 18) != Some(machine) {
            return Err(LoadElfError::BadMachine);
        }
        let bias = match role {
            Role::Program => {
                executable_load_bias(rd_u16(bytes, 16).ok_or(LoadElfError::TooSmall)?)?
            }
            Role::Static => 0,
            Role::Interpreter => 0x7000_0000,
        };
        let entry = rd_u64(bytes, 0x18).ok_or(LoadElfError::TooSmall)? as usize;
        let phoff = rd_u64(bytes, 0x20).ok_or(LoadElfError::TooSmall)? as usize;
        let phentsize = rd_u16(bytes, 0x36).ok_or(LoadElfError::TooSmall)? as usize;
        let phnum = rd_u16(bytes, 0x38).ok_or(LoadElfError::TooSmall)? as usize;
        if phentsize < 56 || phnum == 0 {
            return Err(LoadElfError::Parse);
        }
        let header = Self { entry,
                            phoff,
                            phentsize,
                            phnum,
                            bias };
        header.table_end()?;
        Ok(header)
    }

    pub fn table_end(&self) -> Result<usize, LoadElfError> {
        self.phnum
            .checked_mul(self.phentsize)
            .and_then(|len| {
                self.phoff
                    .checked_add(len)
            })
            .ok_or(LoadElfError::Parse)
    }
}

/// 已验证区间和页权限的 PT_LOAD。end 为用户 VA 的开区间上界。
#[derive(Clone, Copy)]
pub(super) struct Segment {
    pub base : usize,
    pub end : usize,
    pub offset : usize,
    pub filesz : usize,
    pub perm : PagePerm,
}

impl Segment {
    pub fn parse(ph : &[u8], bias : usize, limit : usize) -> Result<Self, LoadElfError> {
        let value = |offset| {
            rd_u64(ph, offset).map(|v| v as usize)
                              .ok_or(LoadElfError::Parse)
        };
        let offset = value(8)?;
        let base = bias.checked_add(value(16)?)
                       .ok_or(LoadElfError::Parse)?;
        let filesz = value(32)?;
        let memsz = value(40)?;
        let end = base.checked_add(memsz)
                      .ok_or(LoadElfError::Parse)?;
        if filesz > memsz ||
           end > limit ||
           offset.checked_add(filesz)
                 .is_none()
        {
            return Err(LoadElfError::Parse);
        }
        let perm = perm_from_pf(rd_u32(ph, 4).ok_or(LoadElfError::Parse)?);
        Ok(Self { base,
                  end,
                  offset,
                  filesz,
                  perm })
    }

    /// 裁出与目标区间重叠的文件及 BSS 范围。偏移最多推进到文件数据的末端。
    pub fn clip(self, start : usize, limit : usize) -> Option<Self> {
        let base = self.base.max(start);
        let end = self.end.min(limit);
        if base >= end {
            return None;
        }
        let skipped = (base - self.base).min(self.filesz);
        Some(Self { base,
                    end,
                    offset : self.offset + skipped,
                    filesz : (self.filesz - skipped).min(end - base),
                    perm : self.perm })
    }

    pub fn on_page(self, page : usize) -> Option<Self> {
        self.clip(page, page.checked_add(PAGE_SIZE)?)
    }

    /// 返回只占整页的 BSS 区间。边缘页可能还包含相邻段的文件数据。
    pub fn full_bss_pages(&self) -> core::ops::Range<usize> {
        let start = (self.base + self.filesz).div_ceil(PAGE_SIZE) * PAGE_SIZE;
        start..self.end / PAGE_SIZE * PAGE_SIZE
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pie(machine : u16) -> [u8; 64] {
        let mut bytes = [0; 64];
        bytes[..6].copy_from_slice(b"\x7fELF\x02\x01");
        bytes[16..18].copy_from_slice(&ET_DYN.to_le_bytes());
        bytes[18..20].copy_from_slice(&machine.to_le_bytes());
        bytes[24..32].copy_from_slice(&0x1234u64.to_le_bytes());
        bytes[32..40].copy_from_slice(&64u64.to_le_bytes());
        bytes[54..56].copy_from_slice(&56u16.to_le_bytes());
        bytes[56..58].copy_from_slice(&2u16.to_le_bytes());
        bytes
    }

    #[test]
    fn each_image_role_validates_target_before_selecting_bias() {
        for (machine, other) in [(243, 258),
                                 (258, 243)]
        {
            let mut bytes = pie(machine);
            for (role, bias) in [(Role::Static, 0),
                                 (Role::Program, USER_PIE_BASE),
                                 (Role::Interpreter, 0x7000_0000)]
            {
                let header = Header::parse(&bytes, machine, role).unwrap();
                assert_eq!(header.entry, 0x1234);
                assert_eq!(header.bias, bias);
                assert_eq!(header.table_end()
                                 .unwrap(),
                           64 + 56 * 2);
                assert!(matches!(Header::parse(&bytes, other, role),
                                 Err(LoadElfError::BadMachine)));
            }
            bytes[16..18].copy_from_slice(&ET_EXEC.to_le_bytes());
            assert_eq!(Header::parse(&bytes, machine, Role::Program).unwrap()
                                                                    .bias,
                       0);
        }
    }

    #[test]
    fn shared_page_keeps_only_the_segments_file_and_bss_bytes() {
        let segment = Segment { base : 0x1F00,
                                end : 0x3500,
                                offset : 0x2F00,
                                filesz : 0x180,
                                perm : PagePerm::R };
        let first = segment.on_page(0x1000)
                           .unwrap();
        assert_eq!((first.base, first.end, first.offset, first.filesz),
                   (0x1F00, 0x2000, 0x2F00, 0x100));
        let mixed = segment.on_page(0x2000)
                           .unwrap();
        assert_eq!((mixed.base, mixed.end, mixed.offset, mixed.filesz),
                   (0x2000, 0x3000, 0x3000, 0x80));
        let bss = segment.on_page(0x3000)
                         .unwrap();
        assert_eq!((bss.base, bss.end, bss.offset, bss.filesz),
                   (0x3000, 0x3500, 0x3080, 0));
        assert!(segment.on_page(0)
                       .is_none());
        assert!(segment.on_page(0x4000)
                       .is_none());
    }

    #[test]
    fn short_or_wrapped_headers_fail_before_loading() {
        let mut bytes = pie(258);
        for size in 0..64 {
            assert!(matches!(Header::parse(&bytes[..size], 258, Role::Program),
                             Err(LoadElfError::TooSmall)));
        }
        assert_eq!(rd_u16(&bytes, usize::MAX), None);
        assert_eq!(rd_u32(&bytes, usize::MAX - 1), None);
        assert_eq!(rd_u64(&bytes, usize::MAX - 2), None);
        bytes[32..40].copy_from_slice(&u64::MAX.to_le_bytes());
        assert!(matches!(Header::parse(&bytes, 258, Role::Interpreter),
                         Err(LoadElfError::Parse)));
    }

    #[test]
    fn load_segments_obey_exclusive_limit_and_keep_partial_bss_edges() {
        let mut ph = [0; 56];
        ph[4..8].copy_from_slice(&5u32.to_le_bytes());
        ph[8..16].copy_from_slice(&0x180u64.to_le_bytes());
        ph[16..24].copy_from_slice(&0x1180u64.to_le_bytes());
        ph[32..40].copy_from_slice(&0xF00u64.to_le_bytes());
        ph[40..48].copy_from_slice(&0x4000u64.to_le_bytes());
        let segment = Segment::parse(&ph, 0x1000, 0x6180).unwrap();
        assert_eq!(segment.base, 0x2180);
        assert_eq!(segment.offset, 0x180);
        assert_eq!(segment.perm,
                   PagePerm::U | PagePerm::R | PagePerm::X);
        assert_eq!(segment.full_bss_pages(), 0x4000..0x6000);
        assert!(Segment::parse(&ph, 0x1000, 0x617F).is_err());
        assert!(Segment::parse(&ph, usize::MAX, usize::MAX).is_err());
        ph[32..40].copy_from_slice(&0x4001u64.to_le_bytes());
        assert!(Segment::parse(&ph, 0, usize::MAX).is_err());
    }
}
