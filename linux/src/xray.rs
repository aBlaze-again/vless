use crate::data::{exe_dir, Settings, VlessKey};
use std::fs;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};

#[cfg(windows)]
use std::os::windows::process::CommandExt;

pub const CREATE_NO_WINDOW: u32 = 0x0800_0000;

// Job Object: если клиент упадёт/его убьют, xray.exe будет убит вместе с ним.
// Это исключает "второй xray" с тем же UUID с того же IP -> провайдер не банит.
#[cfg(windows)]
mod job {
    use std::ffi::c_void;
    use std::mem::zeroed;

    #[link(name = "kernel32")]
    extern "system" {
        fn CreateJobObjectW(attrs: *mut c_void, name: *const u16) -> *mut c_void;
        fn SetInformationJobObject(job: *mut c_void, class: i32, info: *const c_void, len: u32)
            -> i32;
        fn AssignProcessToJobObject(job: *mut c_void, process: *mut c_void) -> i32;
        fn OpenProcess(access: u32, inherit: i32, pid: u32) -> *mut c_void;
        fn CloseHandle(handle: *mut c_void) -> i32;
    }

    const JOB_OBJECT_EXTENDED_LIMIT_INFORMATION: i32 = 9;
    const JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE: u32 = 0x2000;
    const PROCESS_SET_QUOTA: u32 = 0x0100;
    const PROCESS_TERMINATE: u32 = 0x0001;

    #[repr(C)]
    struct BasicLimit {
        per_process_user_time_limit: i64,
        per_job_user_time_limit: i64,
        limit_flags: u32,
        minimum_working_set_size: usize,
        maximum_working_set_size: usize,
        active_process_limit: u32,
        affinity: usize,
        priority_class: u32,
        scheduling_class: u32,
    }

    #[repr(C)]
    struct IoCounters {
        read_operation_count: u64,
        write_operation_count: u64,
        other_operation_count: u64,
        read_transfer_count: u64,
        write_transfer_count: u64,
        other_transfer_count: u64,
    }

    #[repr(C)]
    struct ExtendedLimit {
        basic: BasicLimit,
        io: IoCounters,
        process_memory_limit: usize,
        job_memory_limit: usize,
        peak_process_memory_used: usize,
        peak_job_memory_used: usize,
    }

    pub struct Job(*mut c_void);

    impl Job {
        pub fn new() -> Option<Self> {
            unsafe {
                let handle = CreateJobObjectW(std::ptr::null_mut(), std::ptr::null());
                if handle.is_null() {
                    return None;
                }
                let mut info: ExtendedLimit = zeroed();
                info.basic.limit_flags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
                let ok = SetInformationJobObject(
                    handle,
                    JOB_OBJECT_EXTENDED_LIMIT_INFORMATION,
                    &info as *const _ as *const c_void,
                    std::mem::size_of::<ExtendedLimit>() as u32,
                );
                if ok == 0 {
                    let _ = CloseHandle(handle);
                    return None;
                }
                Some(Job(handle))
            }
        }

        pub fn assign(&self, pid: u32) {
            unsafe {
                let process = OpenProcess(PROCESS_SET_QUOTA | PROCESS_TERMINATE, 0, pid);
                if process.is_null() {
                    return;
                }
                let _ = AssignProcessToJobObject(self.0, process);
                let _ = CloseHandle(process);
            }
        }
    }

    impl Drop for Job {
        fn drop(&mut self) {
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

pub struct Xray {
    child: Option<Child>,
    #[cfg(windows)]
    job: Option<job::Job>,
    config_path: PathBuf,
}

impl Xray {
    pub fn new() -> Self {
        let config_path = exe_dir().join("xray_runtime.json");
        // Подчищаем конфиг, оставшийся после аварийного завершения.
        let _ = fs::remove_file(&config_path);
        Self {
            child: None,
            #[cfg(windows)]
            job: job::Job::new(),
            config_path,
        }
    }

    /// true, пока процесс жив; если он умер — запоминаем это.
    pub fn is_running(&mut self) -> bool {
        let Some(child) = self.child.as_mut() else {
            return false;
        };
        match child.try_wait() {
            Ok(None) => true,
            _ => {
                self.child = None;
                false
            }
        }
    }

    pub fn start(&mut self, key: &VlessKey, settings: &Settings) -> Result<(), String> {
        self.stop();
        let xray_path = exe_dir().join("xray");
        if !xray_path.exists() {
            return Err("xray.exe not found next to the client".to_string());
        }
        let config = crate::vless::build_config(key, settings);
        fs::write(&self.config_path, config).map_err(|e| format!("Cannot write config: {e}"))?;

        let mut cmd = Command::new(&xray_path);
        cmd.arg("-c")
            .arg(&self.config_path)
            .current_dir(exe_dir())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        #[cfg(windows)]
        cmd.creation_flags(CREATE_NO_WINDOW);

        let child = cmd.spawn().map_err(|e| format!("Xray start error: {e}"))?;
        #[cfg(windows)]
        if let Some(job) = &self.job {
            job.assign(child.id());
        }
        self.child = Some(child);
        Ok(())
    }

    pub fn stop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let pid = child.id();
            // Мягкая попытка: даём xray убрать TUN-маршруты и WFP-фильтры.
            soft_kill(pid);
            let deadline = std::time::Instant::now() + std::time::Duration::from_millis(1500);
            loop {
                match child.try_wait() {
                    Ok(Some(_)) => break,
                    Ok(None) if std::time::Instant::now() < deadline => {
                        std::thread::sleep(std::time::Duration::from_millis(50));
                    }
                    _ => {
                        let _ = child.kill();
                        let _ = child.wait();
                        break;
                    }
                }
            }
        }
        let _ = fs::remove_file(&self.config_path);
    }
}

impl Drop for Xray {
    fn drop(&mut self) {
        self.stop();
    }
}

fn soft_kill(pid: u32) {
    #[cfg(windows)]
    {
        let _ = Command::new("taskkill.exe")
            .args(["/PID", &pid.to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .status();
    }
    let _ = pid;
}
