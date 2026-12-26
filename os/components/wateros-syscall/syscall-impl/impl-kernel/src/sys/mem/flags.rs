//! Linux mmap / mprotect 参数解码，MM 只接收语义权限与映射标志。

use api_v0::ErrNo;
use mm::api::{flags::MapFlags, perm::PagePerm};

const PROT_READ : usize = 1;
const PROT_WRITE : usize = 2;
const PROT_EXEC : usize = 4;

pub(super) fn protection(raw : usize) -> Result<PagePerm, ErrNo> {
    if raw & !(PROT_READ | PROT_WRITE | PROT_EXEC) != 0 {
        return Err(ErrNo::EINVAL);
    }
    let mut perm = PagePerm::U;
    if raw & PROT_READ != 0 {
        perm |= PagePerm::R;
    }
    // Sv39 的 W=1、R=0 是保留编码。两个架构沿用可写映射隐含可读的约定。
    if raw & PROT_WRITE != 0 {
        perm |= PagePerm::R | PagePerm::W;
    }
    if raw & PROT_EXEC != 0 {
        perm |= PagePerm::X;
    }
    Ok(perm)
}

const MAP_SHARED : usize = 1;
const MAP_PRIVATE : usize = 2;
const MAP_SHARED_VALIDATE : usize = 3;
const MAP_TYPE : usize = 0x0F;
const MAP_FIXED : usize = 0x10;
const MAP_ANONYMOUS : usize = 0x20;
const MAP_FIXED_NOREPLACE : usize = 0x0010_0000;

// 沿用普通 mmap 接受的兼容标志。这些位目前不改变 MM 行为，严格模式不接受它们。
const COMPAT_FLAGS : usize =
    0x0100 | 0x0800 | 0x1000 | 0x2000 | 0x4000 | 0x8000 | 0x1_0000 | 0x2_0000 | 0x4_0000 | 0x8_0000;

pub(super) fn mapping_flags(raw : usize) -> Result<MapFlags, ErrNo> {
    let extra = raw & !(MAP_SHARED_VALIDATE | MAP_FIXED | MAP_FIXED_NOREPLACE | MAP_ANONYMOUS);
    let strict = raw & MAP_SHARED_VALIDATE == MAP_SHARED_VALIDATE;
    if strict && extra != 0 {
        return Err(ErrNo::EOPNOTSUPP);
    }
    if extra & !COMPAT_FLAGS != 0 || raw & MAP_FIXED != 0 && raw & MAP_FIXED_NOREPLACE != 0 {
        return Err(ErrNo::EINVAL);
    }

    // MAP_SHARED_VALIDATE 是独立的类型值，不能同时给 MM 发送 SHARED 和 PRIVATE。
    let mut flags = match raw & MAP_TYPE {
        MAP_PRIVATE => MapFlags::PRIVATE,
        MAP_SHARED => MapFlags::SHARED,
        MAP_SHARED_VALIDATE if raw & MAP_ANONYMOUS == 0 => MapFlags::SHARED,
        _ => return Err(ErrNo::EINVAL),
    };
    if raw & MAP_ANONYMOUS != 0 {
        flags |= MapFlags::ANONYMOUS;
    }
    if raw & MAP_FIXED != 0 {
        flags |= MapFlags::FIXED;
    }
    if raw & MAP_FIXED_NOREPLACE != 0 {
        flags |= MapFlags::FIXED_NOREPLACE;
    }
    Ok(flags)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mapping_type_is_exclusive() {
        assert_eq!(mapping_flags(MAP_SHARED_VALIDATE),
                   Ok(MapFlags::SHARED));
        assert_eq!(mapping_flags(MAP_SHARED_VALIDATE | 0x80000),
                   Err(ErrNo::EOPNOTSUPP));
        assert_eq!(mapping_flags(MAP_SHARED_VALIDATE | MAP_ANONYMOUS),
                   Err(ErrNo::EINVAL));
        assert_eq!(mapping_flags(MAP_PRIVATE | MAP_FIXED | MAP_FIXED_NOREPLACE),
                   Err(ErrNo::EINVAL));
        assert_eq!(mapping_flags(MAP_PRIVATE | MAP_ANONYMOUS),
                   Ok(MapFlags::PRIVATE | MapFlags::ANONYMOUS));
    }

    #[test]
    fn protection_rejects_unknown_bits_before_touching_mappings() {
        assert_eq!(protection(0), Ok(PagePerm::U));
        assert_eq!(protection(PROT_WRITE),
                   Ok(PagePerm::U | PagePerm::R | PagePerm::W));
        assert_eq!(protection(1 << 40), Err(ErrNo::EINVAL));
    }
}
