//! CLONE_FS 共享 cwd、根目录和 umask。进程映像是独立的写时复制快照。
//! 调用者在 VFS 注册表锁内完成操作，文件系统上下文编号不依赖任务编号。

use alloc::{collections::BTreeMap, string::String, sync::Arc, vec::Vec};

pub const PATH_MAX : usize = 256;

#[derive(Clone)]
struct FsContext {
    cwd : String,
    root : String,
    umask : u32,
}

impl Default for FsContext {
    fn default() -> Self {
        Self { cwd : String::from("/"),
               root : String::from("/"),
               umask : 0o022 }
    }
}

#[derive(Clone, Default)]
struct ExecInfo {
    path : Option<String>,
    argv : Option<Vec<String>>,
    env : Option<Vec<String>>,
    auxv : Option<Vec<u8>>,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct ContextId(usize);

struct Binding {
    fs : ContextId,
    image : Arc<ExecInfo>,
}

pub struct PerTaskCwdRegistry {
    tasks : BTreeMap<task::TaskId, Binding>,
    contexts : BTreeMap<ContextId, (usize, FsContext)>,
    next : usize,
}

impl PerTaskCwdRegistry {
    pub const fn new() -> Self {
        Self { tasks : BTreeMap::new(),
               contexts : BTreeMap::new(),
               next : 0 }
    }

    fn create(&mut self, fs : FsContext) -> ContextId {
        let id = ContextId(self.next);
        self.next = self.next
                        .checked_add(1)
                        .expect("filesystem context id exhausted");
        self.contexts
            .insert(id, (1, fs));
        id
    }

    fn binding(&mut self, task : task::TaskId) -> &mut Binding {
        if !self.tasks
                .contains_key(&task)
        {
            self.init_task_cwd(task);
        }
        self.tasks
            .get_mut(&task)
            .expect("task binding just initialized")
    }

    fn context(&self, task : task::TaskId) -> Option<&FsContext> {
        let id = self.tasks
                     .get(&task)?
                     .fs;
        Some(&self.contexts[&id].1)
    }

    fn context_mut(&mut self, task : task::TaskId) -> &mut FsContext {
        let id = self.binding(task)
                     .fs;
        &mut self.contexts
                 .get_mut(&id)
                 .expect("bound filesystem context")
                 .1
    }

    pub fn init_task_cwd(&mut self, task : task::TaskId) {
        self.drop_task(task);
        let fs = self.create(FsContext::default());
        self.tasks
            .insert(task, Binding { fs,
                                    image : Arc::default() });
    }

    pub fn ensure_task_cwd(&mut self, task : task::TaskId) { self.binding(task); }

    pub fn get_cwd(&self, task : task::TaskId) -> &str {
        self.context(task)
            .map_or("/", |ctx| ctx.cwd.as_str())
    }

    pub fn get_cwd_mut(&mut self, task : task::TaskId) -> &mut String {
        &mut self.context_mut(task)
                 .cwd
    }

    pub fn get_root(&self, task : task::TaskId) -> &str {
        self.context(task)
            .map_or("/", |ctx| ctx.root.as_str())
    }

    pub fn set_root(&mut self, task : task::TaskId, root : String) {
        self.context_mut(task)
            .root = root;
    }

    pub fn umask(&self, task : task::TaskId) -> u32 {
        self.context(task)
            .map_or(0o022, |ctx| ctx.umask)
    }

    pub fn replace_umask(&mut self, task : task::TaskId, mask : u32) -> u32 {
        core::mem::replace(&mut self.context_mut(task)
                                    .umask,
                           mask & 0o777)
    }

    pub fn drop_task(&mut self, task : task::TaskId) {
        if let Some(binding) = self.tasks
                                   .remove(&task)
        {
            let (count, _) = self.contexts
                                 .get_mut(&binding.fs)
                                 .expect("bound filesystem context");
            *count -= 1;
            if *count == 0 {
                self.contexts
                    .remove(&binding.fs);
            }
        }
    }

    /// child 与 parent 相同时用于 unshare，先取得完整快照再解除旧绑定。
    pub fn copy_cwd_from_parent(&mut self, child : task::TaskId, parent : task::TaskId) {
        let image = self.binding(parent)
                        .image
                        .clone();
        let snapshot = self.context_mut(parent)
                           .clone();
        self.drop_task(child);
        let fs = self.create(snapshot);
        self.tasks
            .insert(child, Binding { fs, image });
    }

    pub fn share_cwd_from_parent(&mut self, child : task::TaskId, parent : task::TaskId) {
        if child == parent {
            return;
        }
        self.drop_task(child);
        let source = self.binding(parent);
        let binding = Binding { fs : source.fs,
                                image : source.image.clone() };
        self.contexts
            .get_mut(&binding.fs)
            .expect("parent filesystem context")
            .0 += 1;
        self.tasks
            .insert(child, binding);
    }

    pub fn set_exe_path(&mut self, task : task::TaskId, path : &str) {
        Arc::make_mut(&mut self.binding(task)
                               .image).path = Some(String::from(path));
    }

    pub fn get_exe_path(&self, task : task::TaskId) -> Option<&str> {
        self.tasks
            .get(&task)?
            .image
            .path
            .as_deref()
    }

    pub fn set_argv(&mut self, task : task::TaskId, argv : Vec<String>) {
        Arc::make_mut(&mut self.binding(task)
                               .image).argv = Some(argv);
    }

    pub fn get_argv(&self, task : task::TaskId) -> Option<&[String]> {
        self.tasks
            .get(&task)?
            .image
            .argv
            .as_deref()
    }

    pub fn set_env(&mut self, task : task::TaskId, env : Vec<String>) {
        Arc::make_mut(&mut self.binding(task)
                               .image).env = Some(env);
    }

    pub fn get_env(&self, task : task::TaskId) -> Option<&[String]> {
        self.tasks
            .get(&task)?
            .image
            .env
            .as_deref()
    }

    pub fn set_auxv(&mut self, task : task::TaskId, auxv : Vec<u8>) {
        Arc::make_mut(&mut self.binding(task)
                               .image).auxv = Some(auxv);
    }

    pub fn get_auxv(&self, task : task::TaskId) -> Option<&[u8]> {
        self.tasks
            .get(&task)?
            .image
            .auxv
            .as_deref()
    }
}
