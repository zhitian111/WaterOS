//! 从统一的 VMA 和架构提供的用户叶页生成进程映射快照。

use crate::{AddressSpace, PageTable, VmaKind};
use alloc::vec::Vec;
use api_v0::addr::{VirtAddr, PAGE_SIZE};

impl<P : PageTable> AddressSpace<P> {
    /// 汇总页表叶子与 VMA 元数据，供 procfs/debugger 只读观察。
    pub(crate) fn user_mapping_snapshot(&self) -> Vec<api_v0::user_mapping::UserMappingSnapshot> {
        use api_v0::user_mapping::{UserMappingKind, UserMappingSnapshot};

        let leaves = self.table
                         .user_leaves();
        let resident_in = |start : usize, end : usize| {
            leaves.iter()
                  .filter(|leaf| leaf.addr >= start && leaf.addr < end)
                  .count()
        };
        let mut mappings = Vec::new();

        for vma in self.vmas.iter() {
            let kind = match vma.kind {
                VmaKind::Anonymous => UserMappingKind::Anonymous,
                VmaKind::File => UserMappingKind::File,
                VmaKind::Heap => UserMappingKind::Heap,
                VmaKind::Stack => UserMappingKind::Stack,
                VmaKind::SharedMemory => UserMappingKind::SharedMemory,
                VmaKind::Device => UserMappingKind::Device,
            };
            mappings.push(UserMappingSnapshot { start : vma.start.0,
                                                end : vma.end.0,
                                                perm : vma.perm,
                                                shared : vma.is_shared(),
                                                file_offset : vma.file_offset,
                                                resident_pages : resident_in(vma.start.0,
                                                                             vma.end.0),
                                                kind });
        }
        let mut leaf_mappings : Vec<UserMappingSnapshot> = Vec::new();
        for leaf in leaves {
            if mappings.iter()
                       .any(|mapping| leaf.addr >= mapping.start && leaf.addr < mapping.end)
            {
                continue;
            }
            let page = VirtAddr(leaf.addr);
            let shared = false;
            let (kind, file_offset) =
                if self.range_overlaps_kernel_reserved(page, VirtAddr(leaf.addr + PAGE_SIZE)) {
                    (UserMappingKind::KernelTrampoline, 0)
                } else {
                    (UserMappingKind::Anonymous, 0)
                };
            if let Some(previous) = leaf_mappings.last_mut() {
                let offset_contiguous = kind != UserMappingKind::File ||
                                        previous.file_offset + (previous.end - previous.start) ==
                                        file_offset;
                if previous.end == leaf.addr &&
                   previous.perm == leaf.perm &&
                   previous.shared == shared &&
                   previous.kind == kind &&
                   offset_contiguous
                {
                    previous.end += PAGE_SIZE;
                    previous.resident_pages += 1;
                    continue;
                }
            }
            leaf_mappings.push(UserMappingSnapshot { start : leaf.addr,
                                                     end : leaf.addr + PAGE_SIZE,
                                                     perm : leaf.perm,
                                                     shared,
                                                     file_offset,
                                                     resident_pages : 1,
                                                     kind });
        }
        mappings.extend(leaf_mappings);
        mappings.sort_by_key(|mapping| mapping.start);
        mappings
    }
}
