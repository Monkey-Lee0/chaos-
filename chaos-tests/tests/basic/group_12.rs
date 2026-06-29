// tests/permission_tests.rs

use chaos_tests::*;  // Replace with your crate name
use std::sync::Arc;

// ---------- Helper functions ----------

// Create a normal task (no capabilities)
fn create_normal_task(kern: &Kernel, tag: &str) -> Arc<Task> {
    let task = kern.tasks.spawn(tag);
    // CapSet::new() is all zero by default, no extra action needed
    task
}

// Create a task with a specified capability mask (sets both bits and effective)
fn create_task_with_caps(kern: &Kernel, tag: &str, caps_mask: u64) -> Arc<Task> {
    let task = kern.tasks.spawn(tag);
    let mut guard = task.caps.lock().unwrap();
    guard.bits = caps_mask;
    guard.effective = caps_mask;
    // ambient stays 0
    drop(guard);
    task
}

// Set the current CPU's running task (simulates scheduling so dispatch_syscall can find it)
fn set_current_task(kern: &Kernel, task: &Arc<Task>) {
    let mut cpus = kern.cpus.lock().unwrap();
    cpus[0] = Some(task.clone());
}

// Directly call dispatch_syscall (system call entry point)
fn call_syscall(kern: &Kernel, nr: usize, a0: usize, a1: usize, a2: usize,
                a3: usize, a4: usize, a5: usize) -> Result<usize, &'static str> {
    kern.dispatch_syscall(nr, a0, a1, a2, a3, a4, a5)
}

// ---------- Test cases ----------

// 1. Normal process kills itself → allowed (no CAP_KILL needed)
#[test]
fn test_kill_self_no_cap_allowed() {
    let kern = Kernel::new(64);
    kern.proc_init();

    let task = create_normal_task(&kern, "self");
    set_current_task(&kern, &task);
    let pid = task.id();

    let res = call_syscall(&kern, SYS_KILL, pid, 15, 0, 0, 0, 0);
    assert!(res.is_ok(), "kill self should be allowed, but got {:?}", res);

    let sq = task.sig_queue.lock().unwrap();
    assert_eq!(sq.len(), 1);
    let (sig, sender) = sq.front().unwrap();
    assert_eq!(*sig, 15);
    assert_eq!(*sender, pid as isize);
}

// 2. Normal process kills another process → denied (EPERM)
#[test]
fn test_kill_other_no_cap_denied() {
    let kern = Kernel::new(64);
    kern.proc_init();

    let sender = create_normal_task(&kern, "sender");
    let target = create_normal_task(&kern, "target");
    set_current_task(&kern, &sender);
    let target_pid = target.id();

    let res = call_syscall(&kern, SYS_KILL, target_pid, 15, 0, 0, 0, 0);
    assert_eq!(res, Err("eperm"), "without CAP_KILL, killing another should return EPERM");

    let sq = target.sig_queue.lock().unwrap();
    assert_eq!(sq.len(), 0, "target process should not receive any signal");
}

// 3. Process with CAP_KILL kills another process → allowed
#[test]
fn test_kill_other_with_cap_allowed() {
    let kern = Kernel::new(64);
    kern.proc_init();

    let caps_mask = 1u64 << CAP_KILL;
    let sender = create_task_with_caps(&kern, "sender", caps_mask);
    let target = create_normal_task(&kern, "target");
    set_current_task(&kern, &sender);
    let target_pid = target.id();

    let res = call_syscall(&kern, SYS_KILL, target_pid, 15, 0, 0, 0, 0);
    assert!(res.is_ok(), "with CAP_KILL, killing another should be allowed, but got {:?}", res);

    let sq = target.sig_queue.lock().unwrap();
    assert_eq!(sq.len(), 1);
    let (sig, sender_id) = sq.front().unwrap();
    assert_eq!(*sig, 15);
    assert_eq!(*sender_id, sender.id() as isize);
}

// 4. fork child inherits parent's caps (according to CapSet::inherit logic)
#[test]
fn test_fork_inherits_caps() {
    let kern = Kernel::new(64);
    kern.proc_init();

    let parent_caps_mask = 1u64 << CAP_KILL;
    let parent = create_task_with_caps(&kern, "parent", parent_caps_mask);
    let child = kern.tasks.fork_task(&parent);

    // Get parent's CapSet and compute expected inheritance
    let parent_guard = parent.caps.lock().unwrap();
    let expected = CapSet::inherit(&parent_guard);
    drop(parent_guard);

    let child_guard = child.caps.lock().unwrap();
    assert_eq!(child_guard.bits, expected.bits, "child's bits inheritance incorrect");
    assert_eq!(child_guard.effective, expected.effective, "child's effective inheritance incorrect");
    // ambient is expected to be 0, not checked here
}

// 5. Cross-process signal delivery works (verify has_sig no longer filters sender)
#[test]
fn test_cross_process_signal_delivery() {
    let kern = Kernel::new(64);
    kern.proc_init();

    let sender = create_task_with_caps(&kern, "sender", 1u64 << CAP_KILL);
    let target = create_normal_task(&kern, "target");
    set_current_task(&kern, &sender);

    // Send signal
    let res = call_syscall(&kern, SYS_KILL, target.id(), 15, 0, 0, 0, 0);
    assert!(res.is_ok());

    // Target should detect pending signal
    assert!(target.has_sig(), "target should detect pending signal");

    // After masking, it should not detect
    {
        let mut mask = target.sig_mask.lock().unwrap();
        *mask |= 1u64 << 15;  // mask SIGTERM
    }
    assert!(!target.has_sig(), "after masking, signal should not be detected");
}

// 6. Null signal (signo=0) to another also needs CAP_KILL
#[test]
fn test_kill_0_other_no_cap_denied() {
    let kern = Kernel::new(64);
    kern.proc_init();

    let sender = create_normal_task(&kern, "sender");
    let target = create_normal_task(&kern, "target");
    set_current_task(&kern, &sender);

    // Null signal to another should be denied due to lack of CAP_KILL
    let res = call_syscall(&kern, SYS_KILL, target.id(), 0, 0, 0, 0, 0);
    assert_eq!(res, Err("eperm"), "without CAP_KILL, null signal to another should return EPERM");

    // Null signal to self should be allowed
    let res_self = call_syscall(&kern, SYS_KILL, sender.id(), 0, 0, 0, 0, 0);
    assert!(res_self.is_ok());
}

// 7. Init process is hardcoded protected, cannot be killed (even with CAP_KILL)
#[test]
fn test_init_cannot_be_killed() {
    let kern = Kernel::new(64);
    kern.proc_init();

    let attacker = create_task_with_caps(&kern, "attacker", u64::MAX);
    set_current_task(&kern, &attacker);

    let init_pid = 1;
    let res = call_syscall(&kern, SYS_KILL, init_pid, 15, 0, 0, 0, 0);
    assert_eq!(res, Err("eperm"), "init process cannot be killed");
}