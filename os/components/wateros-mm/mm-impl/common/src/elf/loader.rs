//! 从文件或内存建立独立用户空间，在所有段、入口和用户布局成功后才发布句柄。

use super::header::{rd_u32, Header, Role, Segment, PT_LOAD};
use super::interpreter::read_interp_path;
use super::reader::{read_path_exact, resolve_elf_path};
use super::segments::{map_segment, map_zeroed, prefault_bss};
use crate::{phys_access_addr, AddressSpace, PageTable, UserAddressSpaceCell};
use alloc::borrow::Cow;
use alloc::vec::Vec;
use api_v0::addr::{VirtAddr, VirtPageNum, PAGE_SIZE};
use api_v0::address_space::AddressSpaceOps;
use api_v0::error::MmError;
use api_v0::kernel_bringup::{LoadElfError, LoadedElf};
use api_v0::mmap::PageFaultAccess;
use api_v0::perm::PagePerm;
use frame_alloctor::GlobalPhysFrameAllocator;

const STACK_SIZE : usize = 2 * 1024 * 1024;
const STACK_PREMAP_PAGES : usize = 16;
const PREFERRED_MMAP_BASE : usize = 0x1000_0000;
const USER_HEAP_MMAP_GAP : usize = 64 * 1024 * 1024;

/// 每个后端保留自己的 ELF 机器号、信号返回代码、内核保留窗口和独立的惰性开关。
pub trait ElfTarget: PageTable {
    const MACHINE : u16;
    const STACK_TOP : usize;
    const SIGNAL_RETURN : [u8; 8];
    const LAZY : bool;
    fn prepare_user_space(_aspace : &mut AddressSpace<Self>) -> Result<(), LoadElfError> { Ok(()) }
}

#[derive(Clone, Copy)]
pub(super) enum Source<'a> {
    Path(&'a str),
    Bytes(&'a [u8]),
}

impl Source<'_> {
    /// 将已裁剪的 PT_LOAD 片段复制到同等长度的缓冲，文件尾到内存尾按 ELF 规则清零。
    pub(super) fn fill_segment(self, part : Segment, dst : &mut [u8]) -> Result<(), LoadElfError> {
        debug_assert_eq!(dst.len(), part.end - part.base);
        let (bytes, bss) = dst.split_at_mut(part.filesz);
        if !bytes.is_empty() {
            self.read_exact(part.offset, bytes)?;
        }
        bss.fill(0);
        Ok(())
    }

    fn read_exact(self, offset : usize, dst : &mut [u8]) -> Result<(), LoadElfError> {
        match self {
            Self::Path(path) => read_path_exact(path, offset as u64, dst),
            Self::Bytes(data) => {
                let end = offset.checked_add(dst.len())
                                .ok_or(LoadElfError::Parse)?;
                let bytes = data.get(offset..end)
                                .ok_or(LoadElfError::Parse)?;
                dst.copy_from_slice(bytes);
                Ok(())
            }
        }
    }
}

struct Image<'a> {
    source : Source<'a>,
    header : Header,
    phdrs : Cow<'a, [u8]>,
}

impl<'a> Image<'a> {
    fn read(source : Source<'a>, machine : u16, role : Role) -> Result<Self, LoadElfError> {
        let mut bytes = [0; 64];
        if matches!(source,Source::Bytes(data) if data.len()<bytes.len()) {
            return Err(LoadElfError::TooSmall);
        }
        source.read_exact(0, &mut bytes)?;
        let header = Header::parse(&bytes, machine, role)?;
        let end = header.table_end()?;
        let phdrs = match source {
            Source::Bytes(data) => Cow::Borrowed(data.get(header.phoff..end)
                                                     .ok_or(LoadElfError::Parse)?),
            Source::Path(path) => {
                let len = end - header.phoff;
                let mut table = Vec::new();
                table.try_reserve_exact(len)
                     .map_err(|_| MmError::OutOfMemory)?;
                table.resize(len, 0);
                read_path_exact(path, header.phoff as u64, &mut table)?;
                Cow::Owned(table)
            }
        };
        Ok(Self { source,
                  header,
                  phdrs })
    }

    fn map<P : ElfTarget>(&self,
                          space : &mut AddressSpace<P>)
                          -> Result<MappedImage, LoadElfError> {
        let entry = self.header
                        .bias
                        .checked_add(self.header.entry)
                        .ok_or(LoadElfError::Parse)?;
        let mut start = usize::MAX;
        let mut end = 0;
        let mut instruction = [0; 4];
        let instruction_end = entry.checked_add(instruction.len())
                                   .ok_or(LoadElfError::Parse)?;
        let mut has_entry = false;
        // 仅当前映像内的 PT_LOAD 可以共页。解释器使用独立记录。
        let mut mapped = Vec::new();
        for ph in self.phdrs
                      .chunks_exact(self.header
                                        .phentsize)
        {
            if rd_u32(ph, 0) != Some(PT_LOAD) {
                continue;
            }
            let segment = Segment::parse(ph, self.header.bias, P::USER_VA_LIMIT)?;
            mapped.try_reserve(1)
                  .map_err(|_| MmError::OutOfMemory)?;
            map_segment(space, self.source, segment, &mapped)?;
            mapped.push(segment);
            start = start.min(segment.base);
            end = end.max(segment.end);
            // 入口指令也可能跨两个段。各段在文件中的偏移未必连续。
            if let Some(part) = segment.clip(entry, instruction_end) {
                if part.base == entry {
                    has_entry = part.filesz != 0;
                }
                self.source
                    .fill_segment(part,
                                  &mut instruction[part.base - entry..part.end - entry])?;
            }
        }
        if !has_entry {
            return Err(LoadElfError::Parse);
        }
        if P::LAZY && matches!(self.source, Source::Path(_)) {
            prefault_bss(space, &mapped)?;
        }
        Ok(MappedImage { entry,
                         instruction,
                         start,
                         end })
    }

    fn verify_entry<P : ElfTarget>(space : &mut AddressSpace<P>,
                                   image : &MappedImage)
                                   -> Result<(), LoadElfError> {
        let expected = image.instruction;
        // 一条指令可以跨页。两个虚拟页不一定落在相邻物理帧。
        let mut done = 0;
        while done < expected.len() {
            let va = VirtAddr(image.entry
                                   .checked_add(done)
                                   .ok_or(LoadElfError::Parse)?);
            if P::LAZY &&
               space.translate_addr(va)?
                    .is_none()
            {
                space.handle_vma_page_fault(&mut GlobalPhysFrameAllocator,
                                            va,
                                            PageFaultAccess::Execute)?;
            }
            let pa = space.translate_addr(va)?
                          .ok_or(LoadElfError::Parse)?;
            let len = (PAGE_SIZE - va.page_offset()).min(expected.len() - done);
            // SAFETY: 未发布地址空间中的已映射页，len 限于当前页剩余部分。
            let mapped =
                unsafe { core::slice::from_raw_parts(phys_access_addr(pa.0) as *const u8, len) };
            if mapped != &expected[done..done + len] {
                return Err(LoadElfError::Parse);
            }
            done += len;
        }
        Ok(())
    }
}

struct MappedImage {
    entry : usize,
    instruction : [u8; 4],
    start : usize,
    end : usize,
}

fn map_stack<P : ElfTarget>(space : &mut AddressSpace<P>) -> Result<(), LoadElfError> {
    let top = VirtAddr(P::STACK_TOP).floor_page();
    let rw = PagePerm::R | PagePerm::W | PagePerm::U;
    // 保留栈顶所在页，信号返回代码放在再高一页，只有读和执行权限。
    for vpn in top.0 - STACK_PREMAP_PAGES..=top.0 {
        map_zeroed(space, VirtPageNum(vpn), rw, None)?;
    }
    map_zeroed(space,
               VirtPageNum(top.0 + 1),
               PagePerm::R | PagePerm::X | PagePerm::U,
               Some(&P::SIGNAL_RETURN))
}

fn load<P : ElfTarget>(image : Image<'_>) -> Result<LoadedElf, LoadElfError> {
    let mut space = AddressSpace::<P>::new()?;
    P::prepare_user_space(&mut space)?;
    let main = image.map(&mut space)?;
    if image.header.entry == 0 {
        return Err(LoadElfError::Parse);
    }
    map_stack(&mut space)?;
    let stack_bottom = P::STACK_TOP - STACK_SIZE;
    let heap = VirtAddr(main.end).ceil_page()
                                 .start_addr();
    let arena = VirtAddr(heap.0
                             .saturating_add(USER_HEAP_MMAP_GAP)
                             .max(PREFERRED_MMAP_BASE));
    if arena.0 <= heap.0 || arena.0 >= stack_bottom {
        return Err(LoadElfError::Parse);
    }
    space.init_user_layout(heap,
                           heap,
                           arena,
                           arena,
                           VirtAddr(stack_bottom),
                           VirtAddr(P::STACK_TOP + PAGE_SIZE))?;
    Image::verify_entry(&mut space, &main)?;
    let mut entry_pc = main.entry;
    let mut interp_base = 0;
    if let Source::Path(path) = image.source &&
       let Some(interp_path) = read_interp_path(path,
                                                &image.phdrs,
                                                image.header
                                                     .phentsize,
                                                image.header.phnum)?
    {
        let interpreter = Image::read(Source::Path(&interp_path),
                                      P::MACHINE,
                                      Role::Interpreter)?;
        let mapped = interpreter.map(&mut space)?;
        Image::verify_entry(&mut space, &mapped)?;
        interp_base = interpreter.header
                                 .bias;
        entry_pc = mapped.entry;
    }
    let phdr_va = main.start
                      .checked_add(image.header.phoff)
                      .ok_or(LoadElfError::Parse)?;
    let satp = space.satp_value();
    let user_aspace_ptr = UserAddressSpaceCell::into_handle(space)?;
    runtime::logging::trace!("[elf-load] loaded ELF entry={:#x} token={:#x} image=[{:#x},{:#x})",
                             entry_pc,
                             satp,
                             main.start,
                             main.end);
    Ok(LoadedElf { entry_pc,
                   program_entry : main.entry,
                   interp_base,
                   satp,
                   stack_bottom,
                   stack_top : P::STACK_TOP,
                   image_base : main.start,
                   image_size : main.end - main.start,
                   user_aspace_ptr,
                   brk_start : heap.0,
                   brk_current : heap.0,
                   brk_max : arena.0,
                   mmap_arena_base : arena.0,
                   phdr_va,
                   phnum : image.header.phnum,
                   phentsize : image.header
                                    .phentsize })
}

/// 文件路径装载支持 PIE 与动态解释器，仅按需读取文件区间。
pub fn from_elf_path<P : ElfTarget>(path : &str) -> Result<LoadedElf, LoadElfError> {
    let resolved = resolve_elf_path(path)?;
    load::<P>(Image::read(Source::Path(&resolved),
                          P::MACHINE,
                          Role::Program)?)
}

/// 内存中的静态映像使用原虚拟地址，不查找动态解释器。
pub fn from_elf_bytes<P : ElfTarget>(data : &[u8]) -> Result<LoadedElf, LoadElfError> {
    load::<P>(Image::read(Source::Bytes(data),
                          P::MACHINE,
                          Role::Static)?)
}
