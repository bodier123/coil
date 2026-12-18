use anyhow::{Context, Result};
use seccompiler::{BpfProgram, SeccompAction, SeccompFilter, TargetArch};

/// Apply before launching anything. A batch Bazel and all its descendants
/// inherit the restriction, including tests and the program run by Coil.
pub fn enforce() -> Result<()> {
    let blocked = [
        libc::SYS_socket,
        libc::SYS_connect,
        libc::SYS_bind,
        libc::SYS_listen,
        libc::SYS_accept,
        libc::SYS_accept4,
        libc::SYS_sendto,
        libc::SYS_sendmsg,
        libc::SYS_sendmmsg,
        libc::SYS_io_uring_setup,
        libc::SYS_io_uring_enter,
    ];
    // The x32 ABI shares the x86-64 audit architecture.
    let rules = blocked
        .into_iter()
        .flat_map(|nr| [nr, nr | 0x4000_0000])
        .map(|nr| (nr, Vec::new()))
        .collect();
    let filter: BpfProgram = SeccompFilter::new(
        rules,
        SeccompAction::Allow,
        SeccompAction::Errno(libc::EPERM as u32),
        TargetArch::x86_64,
    )?
    .try_into()?;
    seccompiler::apply_filter_all_threads(&filter)
        .context("--offline requires Linux seccomp to block network access")
}

#[test]
fn blocks_socket_creation() {
    use std::net::{Ipv4Addr, UdpSocket};
    use std::process::Command;
    const PROBE: &str = "COIL_TEST_SECCOMP";
    // Keep the filter out of the test runner and its other tests.
    if std::env::var_os(PROBE).is_none() {
        let status = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "offline::blocks_socket_creation"])
            .env(PROBE, "1")
            .status()
            .unwrap();
        assert!(status.success());
        return;
    }
    enforce().unwrap();
    let err = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap_err();
    assert_eq!(err.raw_os_error(), Some(libc::EPERM));
}
