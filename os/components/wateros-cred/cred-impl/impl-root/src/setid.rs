//! setuid/setgid 系列的目标 ID 规划与能力转换。
use super::access::has_cap;
use api_v0::{Capability, CredentialError, Gid, IdChange, ProcessCredentials, Uid};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct IdTriplet {
    /// real UID/GID。
    real : u32,
    /// effective UID/GID，用于权限检查。
    effective : u32,
    /// saved-set UID/GID，用于无特权恢复。
    saved : u32,
}

fn is_current_id(current : IdTriplet, requested : u32) -> bool {
    requested == current.real || requested == current.effective || requested == current.saved
}

fn plan_set_id(current : IdTriplet, requested : u32, privileged : bool) -> Option<IdTriplet> {
    if privileged {
        return Some(IdTriplet { real : requested,
                                effective : requested,
                                saved : requested });
    }
    if requested != current.real && requested != current.saved {
        return None;
    }
    Some(IdTriplet { effective : requested,
                     ..current })
}

fn plan_set_re_id(current : IdTriplet,
                  requested_real : Option<u32>,
                  requested_effective : Option<u32>,
                  privileged : bool)
                  -> Option<IdTriplet> {
    if !privileged {
        if requested_real.is_some_and(|id| id != current.real && id != current.effective) {
            return None;
        }
        if requested_effective.is_some_and(|id| !is_current_id(current, id)) {
            return None;
        }
    }

    let mut next = current;
    if let Some(id) = requested_real {
        next.real = id;
    }
    if let Some(id) = requested_effective {
        next.effective = id;
    }
    if requested_real.is_some() || requested_effective.is_some_and(|id| id != current.real) {
        next.saved = next.effective;
    }
    Some(next)
}

fn plan_set_res_id(current : IdTriplet,
                   requested_real : Option<u32>,
                   requested_effective : Option<u32>,
                   requested_saved : Option<u32>,
                   privileged : bool)
                   -> Option<IdTriplet> {
    if !privileged &&
       [requested_real,
        requested_effective,
        requested_saved].into_iter()
                        .flatten()
                        .any(|id| !is_current_id(current, id))
    {
        return None;
    }

    Some(IdTriplet { real : requested_real.unwrap_or(current.real),
                     effective : requested_effective.unwrap_or(current.effective),
                     saved : requested_saved.unwrap_or(current.saved) })
}

fn plan<T : Copy>(current : IdTriplet,
                  change : IdChange<T>,
                  raw : fn(T) -> u32,
                  privileged : bool)
                  -> Result<IdTriplet, CredentialError> {
    let next = match change {
                   IdChange::Set(id) => plan_set_id(current, raw(id), privileged),
                   IdChange::SetRe(r, e) => plan_set_re_id(current,
                                                           r.map(raw),
                                                           e.map(raw),
                                                           privileged),
                   IdChange::SetRes(r, e, s) => plan_set_res_id(current,
                                                                r.map(raw),
                                                                e.map(raw),
                                                                s.map(raw),
                                                                privileged),
               }.ok_or(CredentialError::PermissionDenied)?;
    if [next.real,
        next.effective,
        next.saved].contains(&u32::MAX)
    {
        return Err(CredentialError::InvalidArgument);
    }
    Ok(next)
}

pub(super) fn user(cred : &mut ProcessCredentials,
                   change : IdChange<Uid>)
                   -> Result<(), CredentialError> {
    let old = IdTriplet { real : cred.real_uid.0,
                          effective : cred.effective_uid.0,
                          saved : cred.saved_uid.0 };
    let next = plan(old,
                    change,
                    |uid| uid.0,
                    has_cap(cred, Capability::Setuid))?;
    if is_current_id(old, 0) && !is_current_id(next, 0) {
        // 只有最后一个 root 身份消失才丢弃 permitted，允许暂时切换 euid 后恢复。
        if !cred.keep_caps {
            cred.caps.permitted = 0;
        }
        cred.caps.effective = 0;
    } else if old.effective == 0 && next.effective != 0 {
        cred.caps.effective = 0;
    } else if old.effective != 0 && next.effective == 0 {
        cred.caps.effective = cred.caps.permitted;
    }
    cred.real_uid = Uid(next.real);
    cred.effective_uid = Uid(next.effective);
    cred.saved_uid = Uid(next.saved);
    cred.fs_uid = cred.effective_uid;
    Ok(())
}

pub(super) fn group(cred : &mut ProcessCredentials,
                    change : IdChange<Gid>)
                    -> Result<(), CredentialError> {
    let old = IdTriplet { real : cred.real_gid.0,
                          effective : cred.effective_gid.0,
                          saved : cred.saved_gid.0 };
    let next = plan(old,
                    change,
                    |gid| gid.0,
                    has_cap(cred, Capability::Setgid))?;
    cred.real_gid = Gid(next.real);
    cred.effective_gid = Gid(next.effective);
    cred.saved_gid = Gid(next.saved);
    cred.fs_gid = cred.effective_gid;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{plan_set_id, plan_set_re_id, plan_set_res_id, IdTriplet};

    const USER : IdTriplet = IdTriplet { real : 100,
                                         effective : 200,
                                         saved : 300 };

    #[test]
    fn privileged_set_id_replaces_all_ids() {
        assert_eq!(plan_set_id(USER, 42, true),
                   Some(IdTriplet { real : 42,
                                    effective : 42,
                                    saved : 42 }));
    }

    #[test]
    fn unprivileged_set_id_only_switches_effective_id() {
        assert_eq!(plan_set_id(USER, 100, false),
                   Some(IdTriplet { real : 100,
                                    effective : 100,
                                    saved : 300 }));
        assert_eq!(plan_set_id(USER, 300, false),
                   Some(IdTriplet { real : 100,
                                    effective : 300,
                                    saved : 300 }));
        assert_eq!(plan_set_id(USER, 400, false), None);
    }

    #[test]
    fn set_re_id_checks_targets_and_updates_saved_id() {
        assert_eq!(plan_set_re_id(USER, Some(200), None, false),
                   Some(IdTriplet { real : 200,
                                    effective : 200,
                                    saved : 200 }));
        assert_eq!(plan_set_re_id(USER, None, Some(100), false),
                   Some(IdTriplet { real : 100,
                                    effective : 100,
                                    saved : 300 }));
        assert_eq!(plan_set_re_id(USER, Some(300), None, false),
                   None);
        assert_eq!(plan_set_re_id(USER, None, Some(400), false),
                   None);
    }

    #[test]
    fn set_res_id_limits_each_non_root_target_to_current_ids() {
        assert_eq!(plan_set_res_id(USER,
                                   Some(200),
                                   Some(300),
                                   Some(100),
                                   false),
                   Some(IdTriplet { real : 200,
                                    effective : 300,
                                    saved : 100 }));
        assert_eq!(plan_set_res_id(USER, None, Some(400), None, false),
                   None);
        assert_eq!(plan_set_res_id(USER,
                                   Some(400),
                                   Some(500),
                                   Some(600),
                                   true),
                   Some(IdTriplet { real : 400,
                                    effective : 500,
                                    saved : 600 }));
    }
}
