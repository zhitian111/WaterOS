//! 线程到凭证的映射。线程独立持有 no_new_privs，进程身份通过 Arc 共享。

extern crate alloc;

use super::{access::has_cap, capability, setid};
use alloc::{collections::BTreeMap, sync::Arc};
use api_v0::*;
use base::sync::MultiprocessorSafeCell;

#[derive(Clone)]
struct Entry {
    process : Arc<MultiprocessorSafeCell<ProcessCredentials>>,
    no_new_privs : bool,
}

impl Entry {
    fn new(process : ProcessCredentials, no_new_privs : bool) -> Self {
        Self { process : Arc::new(MultiprocessorSafeCell::new(process)),
               no_new_privs }
    }

    fn snapshot(&self) -> TaskCredentials {
        TaskCredentials { process : *self.process
                                         .exclusive_access(),
                          no_new_privs : self.no_new_privs }
    }
}

/// 所有访问遵守 registry → process 锁序。锁内只做表操作和纯凭证变换。
pub struct PerTaskCredRegistry {
    tasks : BTreeMap<TaskId, Entry>,
}

impl PerTaskCredRegistry {
    pub const fn new() -> Self { Self { tasks : BTreeMap::new() } }

    fn entry(&self, tid : TaskId) -> &Entry {
        self.tasks
            .get(&tid)
            .unwrap_or_else(|| panic!("[cred] missing live task tid={tid}"))
    }

    /// 未发布、已回滚或已回收的任务返回 None。
    pub fn try_snapshot(&self, tid : TaskId) -> Option<TaskCredentials> {
        self.tasks
            .get(&tid)
            .map(Entry::snapshot)
    }
}

impl CredentialBackend for PerTaskCredRegistry {
    fn current(&self, tid : TaskId) -> ProcessCredentials {
        self.entry(tid)
            .snapshot()
            .process
    }

    fn on_user_task_spawned(&mut self, tid : TaskId) {
        self.tasks
            .insert(tid,
                    Entry::new(ProcessCredentials::ROOT, false));
    }

    fn fork_cred(&mut self, parent : TaskId, child : TaskId) {
        let snapshot = self.entry(parent)
                           .snapshot();
        self.tasks
            .insert(child,
                    Entry::new(snapshot.process, snapshot.no_new_privs));
    }

    fn share_cred(&mut self, parent : TaskId, child : TaskId) {
        let inherited = self.entry(parent)
                            .clone();
        self.tasks
            .insert(child, inherited);
    }

    fn on_exec(&mut self, tid : TaskId, file : ExecFile) {
        let entry = self.entry(tid);
        capability::on_exec(&mut entry.process
                                      .exclusive_access(),
                            file,
                            entry.no_new_privs);
    }

    fn drop_task_cred(&mut self, tid : TaskId) {
        // 只释放此线程的引用。即便最初的 TaskId 被复用，仍存活的线程也保留原凭证。
        self.tasks
            .remove(&tid);
    }
}

impl CredentialMutation for PerTaskCredRegistry {
    fn apply(&mut self,
             tid : TaskId,
             change : CredentialChange<'_>)
             -> Result<(), CredentialError> {
        let entry = self.tasks
                        .get_mut(&tid)
                        .ok_or(CredentialError::MissingTask)?;
        let mut cred = entry.process
                            .exclusive_access();
        match change {
            CredentialChange::User(ids) => setid::user(&mut cred, ids)?,
            CredentialChange::Group(ids) => setid::group(&mut cred, ids)?,
            CredentialChange::Supplementary(groups) => {
                if !has_cap(&cred, Capability::Setgid) {
                    return Err(CredentialError::PermissionDenied);
                }
                if groups.len() > SUPPLEMENTARY_GROUP_COUNT || groups.contains(&Gid(u32::MAX)) {
                    return Err(CredentialError::InvalidArgument);
                }
                cred.supplementary_groups
                    .fill(Gid(0));
                cred.supplementary_groups[..groups.len()].copy_from_slice(groups);
                cred.supplementary_group_len = groups.len();
            }
            CredentialChange::CapSet { effective,
                                       permitted,
                                       inheritable, } => {
                capability::set(&mut cred,
                                effective,
                                permitted,
                                inheritable)?;
            }
            CredentialChange::DropBounding(cap) => capability::drop_bounding(&mut cred, cap)?,
            CredentialChange::SecureKeepCaps(_) if !has_cap(&cred, Capability::Setpcap) => {
                return Err(CredentialError::PermissionDenied);
            }
            CredentialChange::KeepCaps(enabled) | CredentialChange::SecureKeepCaps(enabled) => {
                cred.keep_caps = enabled;
            }
            CredentialChange::NoNewPrivs => entry.no_new_privs = true,
        }
        Ok(())
    }
}

pub(super) static REGISTRY : MultiprocessorSafeCell<PerTaskCredRegistry> =
    MultiprocessorSafeCell::new(PerTaskCredRegistry::new());
