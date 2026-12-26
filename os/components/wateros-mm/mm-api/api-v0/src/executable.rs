//! Shebang 脚本解析与 exec argv 重组（纯逻辑，不依赖 VFS）。
//!
//! 只解析文件开头的 `#!`。解释器名称、PATH 搜索和无 shebang 文本的回退由用户空间决定。

extern crate alloc;

use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

/// shebang 探测窗口上限（与 Linux `BINPRM_BUF_SIZE` 量级一致）；超出窗口的首行内容不参与格式判定。
pub const SHEBANG_PROBE_MAX : usize = 256;

/// 解释器链递归深度上限（防环）；达到上限必须返回错误而不能继续消耗内核栈或文件句柄。
pub const MAX_INTERPRETER_RECURSION : usize = 4;

/// 非 ELF 脚本解析失败原因。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExecResolveError {
    /// 非 ELF 且非可执行文本脚本（无 shebang 或含二进制 NUL 等）。
    NotExecutable,
    /// shebang 行非法或解释器路径为空。
    InvalidShebang,
    /// 解释器链递归过深。
    RecursionLimit,
}

/// 解析成功的 shebang 内容。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedShebang {
    /// 解释器路径（shebang 行第一个 token），未做 PATH 搜索且不含首行 `#!` 前缀。
    pub interpreter : String,
    /// 解释器路径后的可选单个参数。保留内部空白，不在内核中进行 shell 分词。
    pub args : Vec<String>,
}

/// 判断字节前缀是否为当前支持的 ELF64 小端格式；它只检查魔数、类别和字节序，不能证明文件可装载。
#[inline]
pub fn is_elf_prefix(data : &[u8]) -> bool {
    data.len() >= 6 && &data[0..4] == b"\x7FELF" && data[4] == 2 && data[5] == 1
}

/// 解析至多 SHEBANG_PROBE_MAX 字节的开头。只检查首行，脚本正文可以包含任意字节。
/// 满窗口且解释器路径未结束时拒绝执行，防止截断后装载另一个文件。
pub fn parse_shebang_line(data : &[u8]) -> Result<ParsedShebang, ExecResolveError> {
    if !data.starts_with(b"#!") {
        return Err(ExecResolveError::NotExecutable);
    }
    let probe = &data[..data.len()
                            .min(SHEBANG_PROBE_MAX)];
    let end = probe.iter()
                   .position(|&b| b == b'\n')
                   .unwrap_or(probe.len());
    let line = core::str::from_utf8(&probe[2..end]).map_err(|_| ExecResolveError::InvalidShebang)?;
    let body = line.trim_start_matches([' ', '\t']);
    let path_end = body.find([' ', '\t', '\r'])
                       .unwrap_or(body.len());
    if path_end == 0 || line.contains('\0') || (end == SHEBANG_PROBE_MAX && path_end == body.len())
    {
        return Err(ExecResolveError::InvalidShebang);
    }
    let interpreter = String::from(&body[..path_end]);
    let argument = body[path_end..].trim_matches([' ', '\t', '\r']);
    let args = if argument.is_empty() {
        Vec::new()
    } else {
        vec![String::from(argument)]
    };
    Ok(ParsedShebang { interpreter, args })
}

/// 解释器路径、可选参数、脚本路径、原 argv[1..]。解释器名称不影响顺序。
pub fn build_interpreted_argv(script_path : &str,
                              interpreter : &str,
                              shebang_args : &[String],
                              user_argv : &[&str])
                              -> Vec<String> {
    let mut argv = Vec::new();
    argv.push(String::from(interpreter));
    argv.extend(shebang_args.iter()
                            .cloned());
    argv.push(String::from(script_path));
    argv.extend(user_argv.iter()
                         .skip(1)
                         .map(|arg| String::from(*arg)));
    argv
}

/// 与主机单元测试共用的启动自检。
pub fn test() {
    let parsed = parse_shebang_line(b"#!/bin/sh -e\n").expect("valid shebang");
    let argv = build_interpreted_argv("/run/probe",
                                      &parsed.interpreter,
                                      &parsed.args,
                                      &["x", "a"]);
    assert_eq!(argv, ["/bin/sh",
                      "-e",
                      "/run/probe",
                      "a"]);
    assert_eq!(parse_shebang_line(b"echo hi\n"),
               Err(ExecResolveError::NotExecutable));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn script_argv() { test(); }

    #[test]
    fn one_optional_argument() {
        let parsed = parse_shebang_line(b"#!  /usr/bin/env\t-S sh -x  \r\n").unwrap();
        assert_eq!(parsed.interpreter, "/usr/bin/env");
        assert_eq!(parsed.args, ["-S sh -x"]);
    }

    #[test]
    fn preserve_interpreter_even_for_multicall_binaries() {
        let parsed = parse_shebang_line(b"#!/busybox sh\n").unwrap();
        assert_eq!(build_interpreted_argv("/tmp/test",
                                          &parsed.interpreter,
                                          &parsed.args,
                                          &[]),
                   ["/busybox",
                    "sh",
                    "/tmp/test"]);
    }

    #[test]
    fn require_magic_at_offset_zero() {
        for data in [b"\n#!/bin/sh\n".as_slice(),
                     b"echo text",
                     b"\xef\xbb\xbf#!/bin/sh"]
        {
            assert_eq!(parse_shebang_line(data),
                       Err(ExecResolveError::NotExecutable));
        }
    }

    #[test]
    fn reject_invalid_path() {
        for data in [b"#!\t\n".as_slice(),
                     b"#!/bin/s\0h\n",
                     b"#!\xff\n"]
        {
            assert_eq!(parse_shebang_line(data),
                       Err(ExecResolveError::InvalidShebang));
        }
    }

    #[test]
    fn reject_truncated_path() {
        let mut data = [b'x'; SHEBANG_PROBE_MAX];
        data[..2].copy_from_slice(b"#!");
        assert!(parse_shebang_line(&data).is_err());
    }

    #[test]
    fn only_first_line_is_interpreted() {
        assert_eq!(parse_shebang_line(b"#!/bin/sh\n\xff\0").unwrap()
                                                           .interpreter,
                   "/bin/sh");
    }

    #[test]
    fn elf_prefix() {
        assert!(is_elf_prefix(b"\x7fELF\x02\x01"));
        assert!(!is_elf_prefix(b"\x7fELF\x01\x01"));
    }
}
