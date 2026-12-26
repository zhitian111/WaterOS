//! Create the first process. All later launches, waits and shutdown decisions belong to PID 1.

use alloc::{format, vec, vec::Vec};
use mm::api::kernel_bringup::{LoadedElf, PrepareUserStackError};

#[cfg(all(feature = "operator-shell", feature = "operator-run"))]
compile_error!("features `operator-shell` and `operator-run` are mutually exclusive");

/// Build-time requests are plain environment values, never shell command strings.
pub(crate) extern "C" fn launch(_ : usize) -> ! {
    let mode = if cfg!(feature = "operator-run") {
        "run"
    } else if cfg!(any(feature = "operator-shell",
                       feature = "loongson2k1000la"))
    {
        "shell"
    } else {
        "auto"
    };
    let devices: Vec<_> = fs::devfs::active_impl::default_root_block_path()
        .into_iter().chain(fs::devfs::active_impl::partition_block_paths()).collect();
    let env = [format!("WATEROS_MODE={mode}"),
               format!("WATEROS_ROOT_DEVICES={}",
                       devices.join(" ")),
               format!("WATEROS_SCRIPT={}",
                       option_env!("WATEROS_OPERATOR_SCRIPT").unwrap_or("")),
               format!("WATEROS_SHELL={}",
                       option_env!("WATEROS_OPERATOR_SHELL").unwrap_or(""))];
    let mut envp = vec!["PATH=/bin:/sbin:/usr/bin:/usr/sbin",
                        "HOME=/",
                        "TERM=vt100"];
    envp.extend(env.iter()
                   .map(|s| s.as_str()));
    let tid = start_init_process("/init", &["/init"], &envp);
    let result = task::wait_for_task_exit(tid);
    panic!("[init] PID 1 terminated unexpectedly: {result:?}");
}

fn start_init_process(path : &str, argv : &[&str], envp : &[&str]) -> task::TaskId {
    // Keep timer preemption out of the loader's page-table critical sections.
    let state = platform::interrupt::read_global_interrupt_state().expect("read IRQ state");
    platform::interrupt::disable_global_interrupt().expect("mask IRQs for initial ELF");
    let result = mm::kernel_mm::load_program_from_path(path, argv);
    platform::interrupt::restore_global_interrupt_state(state).expect("restore IRQs after ELF");
    let program = result.unwrap_or_else(|err| panic!("[init] load {path}: {err:?}"));
    let args : Vec<&str> = program.argv
                                  .iter()
                                  .map(|a| a.as_str())
                                  .collect();
    let (tid, auxv) = create_user_task_from_loaded_elf_with_argv(&program.elf, &args, envp)
        .unwrap_or_else(|err| panic!("[init] prepare initial stack: {err:?}"));
    let pid = task::process_task_snapshot(tid).expect("initial process registered")
                                              .pid
                                              .raw();
    assert_eq!(pid, 1, "initial process must own PID 1");

    // No CPU may schedule the child until all per-task state is ready.
    cred::on_user_task_spawned(tid);
    vfs::mount_ns::on_user_task_spawned(tid);
    vfs::cwd::on_user_task_spawned_for_elf(tid,
                                           program.executable_path
                                                  .as_str(),
                                           &args);
    vfs::cwd::set_task_cwd(tid, "/").expect("initial cwd");
    vfs::cwd::set_task_env(tid, envp.iter().copied()).expect("initial environment");
    vfs::cwd::set_task_auxv(tid, auxv).expect("initial auxv");
    tty::set_foreground_pgid(pid);
    // Leave the session unattached until init starts its console child (TIOCSCTTY).
    task::start_user_task(tid);
    tid
}

/// 基于已装载 ELF 创建尚未发布的用户任务，并在用户栈上写入 `argv` / `envp`
///（与 `execve` 布局一致）。
fn create_user_task_from_loaded_elf_with_argv(
    loaded : &LoadedElf,
    argv : &[&str],
    envp : &[&str])
    -> Result<(task::TaskId, Vec<u8>), PrepareUserStackError> {
    let prepared = mm::kernel_mm::prepare_elf_user_stack(loaded, argv, envp)?;
    let sp = prepared.sp;
    let (argc, argv_ptr, envp_ptr) = initial_entry_args(sp, argv.len());
    let spec =
        task::user_task_from_loaded_elf(loaded).with_initial_user_sp(sp)
                                               .with_initial_user_args(argc, argv_ptr, envp_ptr);
    Ok((task::create_user_task(spec), prepared.auxv))
}

/// 根据 `prepare_elf_user_stack` 返回的栈顶，推算 argc/argv/envp 指针（与
/// `execve` 用户栈布局一致）。
fn initial_entry_args(sp : usize, argc : usize) -> (usize, usize, usize) {
    let word = core::mem::size_of::<usize>();
    let argv = sp + word;
    let envp = argv + (argc + 1) * word;
    (argc, argv, envp)
}
