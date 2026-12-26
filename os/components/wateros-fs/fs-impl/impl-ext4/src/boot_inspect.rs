//! 启动目录诊断只读取可执行普通文件的 ELF64 小端头部。

fn parse_elf64_le_header(data : &[u8]) -> Option<(u8, u8, u16, u64)> {
    if data.len() < 0x40 {
        return None;
    }
    if &data[0..4] != b"\x7fELF" {
        return None;
    }
    let class = data[4];
    let data_enc = data[5];
    if class != 2 || data_enc != 1 {
        return None;
    }
    let machine = u16::from_le_bytes([data[18], data[19]]);
    let entry = u64::from_le_bytes(data.get(24..32)?
                                       .try_into()
                                       .ok()?);
    Some((class, data_enc, machine, entry))
}

/// 若可执行普通文件的前缀为 ELF64 LE，打印头部字段。
pub(crate) fn log_elf_header(path_display : &str, prefix : &[u8], mode : u16) {
    let Some((class, data, machine, entry)) = parse_elf64_le_header(prefix) else {
        return;
    };
    logging::info!("[fs::boot-tree][elf-exec] path={} mode={:#o} class={} data={} machine={:#x} \
                    entry={:#x}",
                   path_display,
                   mode,
                   class,
                   data,
                   machine,
                   entry);
}
