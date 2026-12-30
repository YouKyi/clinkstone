//! The closed list forbids open, socket, execve, clone and ptrace, among others.
use rustix::process::{Resource, Rlimit, nice, setrlimit};
use seccompiler::{
    BpfProgram, SeccompAction, SeccompCmpArgLen, SeccompCmpOp, SeccompCondition, SeccompFilter,
    SeccompRule, apply_filter,
};
use std::io;

pub fn install() -> io::Result<()> {
    nice(19)?;
    for (resource, limit) in [
        (Resource::As, 512 << 20),
        (Resource::Cpu, 45),
        (Resource::Core, 0),
        (Resource::Fsize, 0),
        (Resource::Nofile, 3),
    ] {
        setrlimit(
            resource,
            Rlimit {
                current: Some(limit),
                maximum: Some(limit),
            },
        )?;
    }
    let mut rules = std::collections::BTreeMap::new();
    for call in [
        libc::SYS_exit,
        libc::SYS_exit_group,
        libc::SYS_futex,
        libc::SYS_clock_gettime,
        libc::SYS_clock_nanosleep,
        libc::SYS_nanosleep,
        libc::SYS_getrandom,
        libc::SYS_madvise,
        libc::SYS_brk,
        libc::SYS_mremap,
        libc::SYS_munmap,
        libc::SYS_mprotect,
        libc::SYS_rt_sigreturn,
        libc::SYS_rt_sigprocmask,
        libc::SYS_sigaltstack,
        libc::SYS_gettid,
        libc::SYS_getpid,
        libc::SYS_sched_yield,
    ] {
        rules.insert(call, vec![]);
    }
    // Even a descriptor inherited by mistake must stay unreadable and unmappable.
    let anon = libc::MAP_ANONYMOUS as u64;
    for (call, arg, op, value) in [
        (libc::SYS_read, 0, SeccompCmpOp::Eq, 0),
        (libc::SYS_write, 0, SeccompCmpOp::Eq, 1),
        (libc::SYS_mmap, 3, SeccompCmpOp::MaskedEq(anon), anon),
    ] {
        let c = SeccompCondition::new(arg, SeccompCmpArgLen::Dword, op, value)
            .map_err(io::Error::other)?;
        rules.insert(
            call,
            vec![SeccompRule::new(vec![c]).map_err(io::Error::other)?],
        );
    }
    let filter = SeccompFilter::new(
        rules,
        SeccompAction::KillProcess,
        SeccompAction::Allow,
        std::env::consts::ARCH
            .try_into()
            .map_err(io::Error::other)?,
    )
    .map_err(io::Error::other)?;
    let program: BpfProgram = filter.try_into().map_err(io::Error::other)?;
    apply_filter(&program).map_err(io::Error::other)
}
