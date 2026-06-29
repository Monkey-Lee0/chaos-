// tests/permission_tests.rs

use chaos_tests::*;  // 请替换为你的 crate 名
use std::sync::Arc;
use std::sync::atomic::Ordering;

// ---------- 辅助函数 ----------

// 创建一个普通任务（无任何能力）
fn create_normal_task(kern: &Kernel, tag: &str) -> Arc<Task> {
    let task = kern.tasks.spawn(tag);
    task.caps.store(0, Ordering::Relaxed);
    task
}

// 创建一个拥有指定能力掩码的任务
fn create_task_with_caps(kern: &Kernel, tag: &str, caps: u64) -> Arc<Task> {
    let task = kern.tasks.spawn(tag);
    task.caps.store(caps, Ordering::Relaxed);
    task
}

// 设置当前 CPU 上的任务（模拟调度，让 dispatch_syscall 能找到当前任务）
fn set_current_task(kern: &Kernel, task: &Arc<Task>) {
    let mut cpus = kern.cpus.lock().unwrap();
    cpus[0] = Some(task.clone());
}

// 直接调用 dispatch_syscall（系统调用入口）
fn call_syscall(kern: &Kernel, nr: usize, a0: usize, a1: usize, a2: usize,
                a3: usize, a4: usize, a5: usize) -> Result<usize, &'static str> {
    kern.dispatch_syscall(nr, a0, a1, a2, a3, a4, a5)
}

// ---------- 测试用例 ----------

// 1. 普通进程杀自己 → 允许（无需 CAP_KILL）
#[test]
fn test_kill_self_no_cap_allowed() {
    let kern = Kernel::new(64);
    kern.proc_init();

    let task = create_normal_task(&kern, "self");
    set_current_task(&kern, &task);
    let pid = task.id();

    let res = call_syscall(&kern, SYS_KILL, pid, 15, 0, 0, 0, 0);
    assert!(res.is_ok(), "杀自己应被允许，但返回 {:?}", res);

    let sq = task.sig_queue.lock().unwrap();
    assert_eq!(sq.len(), 1);
    let (sig, sender) = sq.front().unwrap();
    assert_eq!(*sig, 15);
    assert_eq!(*sender, pid as isize);
}

// 2. 普通进程杀其他进程 → 拒绝（EPERM）
#[test]
fn test_kill_other_no_cap_denied() {
    let kern = Kernel::new(64);
    kern.proc_init();

    let sender = create_normal_task(&kern, "sender");
    let target = create_normal_task(&kern, "target");
    set_current_task(&kern, &sender);
    let target_pid = target.id();

    let res = call_syscall(&kern, SYS_KILL, target_pid, 15, 0, 0, 0, 0);
    assert_eq!(res, Err("eperm"), "无 CAP_KILL 杀别人应返回 EPERM");

    let sq = target.sig_queue.lock().unwrap();
    assert_eq!(sq.len(), 0, "目标进程不应收到信号");
}

// 3. 拥有 CAP_KILL 的进程杀其他进程 → 允许
#[test]
fn test_kill_other_with_cap_allowed() {
    let kern = Kernel::new(64);
    kern.proc_init();

    let caps = 1u64 << CAP_KILL;
    let sender = create_task_with_caps(&kern, "sender", caps);
    let target = create_normal_task(&kern, "target");
    set_current_task(&kern, &sender);
    let target_pid = target.id();

    let res = call_syscall(&kern, SYS_KILL, target_pid, 15, 0, 0, 0, 0);
    assert!(res.is_ok(), "有 CAP_KILL 杀别人应允许，但返回 {:?}", res);

    let sq = target.sig_queue.lock().unwrap();
    assert_eq!(sq.len(), 1);
    let (sig, sender_id) = sq.front().unwrap();
    assert_eq!(*sig, 15);
    assert_eq!(*sender_id, sender.id() as isize);
}

// 4. fork 子进程继承父进程的 caps
#[test]
fn test_fork_inherits_caps() {
    let kern = Kernel::new(64);
    kern.proc_init();

    let parent_caps = 1u64 << CAP_KILL;
    let parent = create_task_with_caps(&kern, "parent", parent_caps);
    let child = kern.tasks.fork_task(&parent);

    let child_caps = child.caps.load(Ordering::Relaxed);
    assert_eq!(child_caps, parent_caps, "子进程应继承父进程的 caps");
}

// 5. 跨进程信号能正常递送（验证 has_sig 不再过滤发送者）
#[test]
fn test_cross_process_signal_delivery() {
    let kern = Kernel::new(64);
    kern.proc_init();

    let sender = create_task_with_caps(&kern, "sender", 1u64 << CAP_KILL);
    let target = create_normal_task(&kern, "target");
    set_current_task(&kern, &sender);

    // 发送信号
    let res = call_syscall(&kern, SYS_KILL, target.id(), 15, 0, 0, 0, 0);
    assert!(res.is_ok());

    // 目标应检测到信号
    assert!(target.has_sig(), "目标应检测到待处理信号");

    // 屏蔽后应检测不到
    {
        let mut mask = target.sig_mask.lock().unwrap();
        *mask |= 1u64 << 15;  // 屏蔽 SIGTERM
    }
    assert!(!target.has_sig(), "屏蔽后不应检测到信号");
}

// 6. 空信号（signo=0）杀别人也需要 CAP_KILL
#[test]
fn test_kill_0_other_no_cap_denied() {
    let kern = Kernel::new(64);
    kern.proc_init();

    let sender = create_normal_task(&kern, "sender");
    let target = create_normal_task(&kern, "target");
    set_current_task(&kern, &sender);

    // 空信号杀别人，应该因为无 CAP_KILL 被拒绝
    let res = call_syscall(&kern, SYS_KILL, target.id(), 0, 0, 0, 0, 0);
    assert_eq!(res, Err("eperm"), "无 CAP_KILL 杀别人（空信号）应返回 EPERM");

    // 空信号杀自己应允许
    let res_self = call_syscall(&kern, SYS_KILL, sender.id(), 0, 0, 0, 0, 0);
    assert!(res_self.is_ok());
}

// 7. init 进程受硬编码保护，不能被杀死（即使有 CAP_KILL）
#[test]
fn test_init_cannot_be_killed() {
    let kern = Kernel::new(64);
    kern.proc_init();

    let attacker = create_task_with_caps(&kern, "attacker", u64::MAX);
    set_current_task(&kern, &attacker);

    let init_pid = 1;
    let res = call_syscall(&kern, SYS_KILL, init_pid, 15, 0, 0, 0, 0);
    assert_eq!(res, Err("eperm"), "init 进程不能被杀死");
}