//! 主机测试与内核 self_test 共用局部表，不修改真实用户进程的凭证。

use super::{has_cap, may_access_inode, may_chown, real_access_credentials, PerTaskCredRegistry};
use api_v0::*;
use CredentialChange::*;
use CredentialError::{InvalidArgument, MissingTask, PermissionDenied};
use IdChange::{Set, SetRes};

const SET_ID : ExecFile = ExecFile { uid : Uid(0),
                                     gid : Gid(23),
                                     mode : 0o6755 };

#[cfg_attr(test, test)]
fn fork_share_and_reuse() {
    let mut table = PerTaskCredRegistry::new();
    table.on_user_task_spawned(1);
    table.apply(1, KeepCaps(true))
         .unwrap();
    table.share_cred(1, 2);
    table.fork_cred(2, 3);
    table.apply(2,
                DropBounding(Capability::SysTime as u32))
         .unwrap();
    assert!(!has_cap(&table.current(1), Capability::SysTime));
    assert!(has_cap(&table.current(3), Capability::SysTime));
    assert!(table.current(3)
                 .keep_caps);
    table.apply(1, User(Set(Uid(1000))))
         .unwrap();
    assert_eq!(table.current(2)
                    .fs_uid,
               Uid(1000));
    assert_eq!(table.current(3)
                    .fs_uid,
               Uid(0));
    table.drop_task_cred(1);
    table.drop_task_cred(1);
    assert!(table.try_snapshot(1)
                 .is_none());
    assert_eq!(table.apply(1, KeepCaps(false)),
               Err(MissingTask));
    table.on_user_task_spawned(1);
    assert_eq!(table.current(1),
               ProcessCredentials::ROOT);
    assert_eq!(table.current(2)
                    .effective_uid,
               Uid(1000));
    for id in 1..=3 {
        table.drop_task_cred(id);
        assert!(table.try_snapshot(id)
                     .is_none());
    }
}

#[cfg_attr(test, test)]
fn uid_and_capabilities() {
    let mut table = PerTaskCredRegistry::new();
    table.on_user_task_spawned(1);
    table.apply(1,
                User(SetRes(None, Some(Uid(1000)), None)))
         .unwrap();
    assert_eq!(table.current(1)
                    .caps
                    .effective,
               0);
    assert_eq!(table.current(1)
                    .caps
                    .permitted,
               ProcessCaps::ROOT.permitted);
    table.apply(1, User(Set(Uid(0))))
         .unwrap();
    assert_eq!(table.current(1),
               ProcessCredentials::ROOT);
    table.fork_cred(1, 2);
    table.apply(2, User(Set(Uid(1000))))
         .unwrap();
    assert_eq!(table.current(2)
                    .caps
                    .permitted,
               0);
    assert_eq!(table.apply(2, User(Set(Uid(0)))),
               Err(PermissionDenied));
    table.apply(1, KeepCaps(true))
         .unwrap();
    table.apply(1, User(Set(Uid(1000))))
         .unwrap();
    let kept = table.current(1);
    assert_eq!(kept.caps.effective, 0);
    assert_eq!(kept.caps.permitted,
               ProcessCaps::ROOT.permitted);
    assert_eq!(table.apply(1, Group(Set(Gid(1000)))),
               Err(PermissionDenied));
    assert_eq!(table.apply(1, Supplementary(&[])),
               Err(PermissionDenied));
    assert_eq!(table.current(1), kept);
    let mask = Capability::Setgid.bit() | Capability::Chown.bit();
    table.apply(1, CapSet { effective : mask,
                            permitted : mask,
                            inheritable : 0 })
         .unwrap();
    table.apply(1, Group(Set(Gid(1000))))
         .unwrap();
    table.apply(1, Supplementary(&[Gid(8)]))
         .unwrap();
    assert!(may_chown(&table.current(1),
                      Uid(0),
                      Gid(0),
                      Some(1000),
                      None));
    table.on_exec(1, ExecFile { mode : 0o755,
                                ..SET_ID });
    assert_eq!(table.current(1)
                    .caps
                    .permitted,
               0);
    assert!(!table.current(1)
                  .keep_caps);
}

#[cfg_attr(test, test)]
fn exec_and_thread_flags() {
    let mut table = PerTaskCredRegistry::new();
    table.on_user_task_spawned(1);
    table.apply(1,
                DropBounding(Capability::Chown as u32))
         .unwrap();
    assert_eq!(table.apply(1, DropBounding(32)),
               Err(InvalidArgument));
    assert_eq!(table.apply(1, CapSet { effective : 0,
                                       permitted:
                                           Capability::Chown.bit(),
                                       inheritable : 0 }),
               Err(PermissionDenied));
    table.apply(1, KeepCaps(true))
         .unwrap();
    table.apply(1, User(Set(Uid(1000))))
         .unwrap();
    table.share_cred(1, 2);
    table.apply(2, NoNewPrivs)
         .unwrap();
    table.fork_cred(2, 3);
    table.share_cred(2, 4);
    assert!(!table.try_snapshot(1)
                  .unwrap()
                  .no_new_privs);
    assert!(table.try_snapshot(4)
                 .unwrap()
                 .no_new_privs);
    table.drop_task_cred(4);
    table.drop_task_cred(2);
    table.on_exec(1, SET_ID);
    let privileged = table.current(1);
    assert_eq!(privileged.real_uid, Uid(1000));
    assert_eq!(privileged.fs_uid, Uid(0));
    assert_eq!(privileged.saved_uid, Uid(0));
    assert_eq!(privileged.saved_gid, Gid(23));
    assert_eq!(privileged.fs_gid, Gid(23));
    assert!(!privileged.keep_caps);
    assert!(!has_cap(&privileged, Capability::Chown));
    assert!(has_cap(&privileged, Capability::Setuid));
    assert!(!may_chown(&privileged,
                       Uid(7),
                       Gid(7),
                       Some(0),
                       None));
    table.on_exec(3, SET_ID);
    assert!(table.try_snapshot(3)
                 .unwrap()
                 .no_new_privs);
    assert_eq!(table.current(3)
                    .saved_uid,
               Uid(1000));
    assert_eq!(table.current(3)
                    .saved_gid,
               Gid(0));
    assert_eq!(table.current(3)
                    .caps
                    .effective,
               0);
    table.on_exec(1, ExecFile { uid : Uid(5),
                                mode : 0o6700,
                                ..SET_ID });
    assert_eq!(table.current(1)
                    .effective_uid,
               Uid(5));
    assert_eq!(table.current(1)
                    .caps
                    .permitted,
               0);
}

#[cfg_attr(test, test)]
fn inode_permissions() {
    let mut table = PerTaskCredRegistry::new();
    table.on_user_task_spawned(1);
    assert_eq!(table.apply(1,
                           Supplementary(&[Gid(1); SUPPLEMENTARY_GROUP_COUNT + 1])),
               Err(InvalidArgument));
    assert_eq!(table.current(1),
               ProcessCredentials::ROOT);
    table.apply(1,
                Supplementary(&[Gid(23),
                                Gid(24)]))
         .unwrap();
    table.apply(1, Supplementary(&[Gid(23)]))
         .unwrap();
    table.apply(1, Group(Set(Gid(1000))))
         .unwrap();
    table.apply(1,
                User(SetRes(None, Some(Uid(1000)), None)))
         .unwrap();
    let user = table.current(1);
    let real = real_access_credentials(user);
    assert!(may_access_inode(&real, Uid(9), Gid(0), 0, 6));
    assert!(may_access_inode(&real, Uid(9), Gid(0), 0o040000, 1));
    assert!(!may_access_inode(&real, Uid(9), Gid(0), 0o644, 1));
    assert!(!may_access_inode(&user, Uid(9), Gid(0), 0o640, 4));
    assert!(!may_access_inode(&user, Uid(1000), Gid(23), 0o077, 4));
    assert!(!may_access_inode(&user, Uid(9), Gid(24), 0o640, 4));
    assert!(may_access_inode(&user, Uid(9), Gid(23), 0o640, 4));
    assert!(!may_access_inode(&user, Uid(9), Gid(23), 0o642, 6));
    assert!(may_access_inode(&user, Uid(9), Gid(1000), 0o070, 7));
    assert!(may_chown(&user, Uid(1000), Gid(0), None, Some(23)));
    assert!(!may_chown(&user, Uid(1000), Gid(0), Some(1), None));
}

#[cfg(feature = "self_test")]
pub fn self_test() {
    log::info!("[cred] self_test begin");
    fork_share_and_reuse();
    uid_and_capabilities();
    exec_and_thread_flags();
    inode_permissions();
    log::info!("[cred] self_test complete; temporary credentials reclaimed");
}
