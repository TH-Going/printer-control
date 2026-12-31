use serde::{Deserialize, Serialize};
use std::process::Command;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WindowsPrinterInfo {
    pub name: String,
    pub port_name: String,
    pub driver_name: String,
    pub is_paused: bool,
    pub is_relay_port: bool,
    pub job_count: u32,
    pub status_text: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WindowsPrintJob {
    pub job_id: u32,
    pub document_name: String,
    pub user_name: String,
    pub status_flags: u32,
    pub status_label: String,
    pub is_paused: bool,
    pub is_printing: bool,
    pub is_error: bool,
    pub total_pages: u32,
    pub pages_printed: u32,
    pub size_bytes: u32,
    pub position: u32,
    pub submitted_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QueueSnapshot {
    pub printer_name: String,
    pub printer_found: bool,
    pub printer_paused: bool,
    pub jobs: Vec<WindowsPrintJob>,
    pub error: Option<String>,
}

/// Shared parser for CUPS `lpq -P <queue>` output (used on macOS & Linux, unit-tested on all OSes).
pub fn parse_cups_lpq_output(stdout: &str, held_job_ids: &[u32]) -> Vec<WindowsPrintJob> {
    let mut jobs = Vec::new();
    let mut in_table = false;
    let mut pos_counter = 0u32;

    for raw_line in stdout.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        if line.starts_with("Rank") && line.contains("Job") && line.contains("Total Size") {
            in_table = true;
            continue;
        }
        if !in_table {
            continue;
        }
        // Expected format: "<rank> <owner> <job_id> <filename...> <size> bytes"
        let parts: Vec<&str> = line.split_whitespace().collect();
        if parts.len() < 5 {
            continue;
        }
        let rank = parts[0];
        let owner = parts[1];
        let Ok(job_id) = parts[2].parse::<u32>() else {
            continue;
        };

        let (size_bytes, doc_end_idx) =
            if parts.last().map(|s| s.eq_ignore_ascii_case("bytes")).unwrap_or(false)
                && parts.len() >= 6
            {
                let sz = parts[parts.len() - 2].parse::<u32>().unwrap_or(0);
                (sz, parts.len() - 2)
            } else {
                let sz = parts[parts.len() - 1].parse::<u32>().unwrap_or(0);
                (sz, parts.len() - 1)
            };

        let doc = if doc_end_idx > 3 {
            parts[3..doc_end_idx].join(" ")
        } else {
            format!("打印任务 #{job_id}")
        };

        pos_counter += 1;
        let rank_low = rank.to_lowercase();
        let is_paused = rank_low.contains("hold")
            || rank_low.contains("held")
            || held_job_ids.contains(&job_id);
        let is_printing = rank_low == "active" && !is_paused;
        let status_label = if is_paused {
            "已暂停等待".to_string()
        } else if is_printing {
            "正在发送打印".to_string()
        } else {
            "排队等待中".to_string()
        };

        jobs.push(WindowsPrintJob {
            job_id,
            document_name: doc,
            user_name: owner.to_string(),
            status_flags: 0,
            status_label,
            is_paused,
            is_printing,
            is_error: false,
            total_pages: 0,
            pages_printed: 0,
            size_bytes,
            position: pos_counter,
            submitted_at: String::new(),
        });
    }

    jobs
}

/// Parse `LC_ALL=C lpstat -v` and `LC_ALL=C lpstat -p` outputs into printer list.
pub fn parse_cups_printers(
    lpstat_v: &str,
    lpstat_p: &str,
    lpstat_o: &str,
    local_print_port: u16,
) -> Vec<WindowsPrinterInfo> {
    use std::collections::HashMap;

    let mut uris: HashMap<String, String> = HashMap::new();
    for line in lpstat_v.lines() {
        // "device for Brother_DCP7195DW_Remote: socket://127.0.0.1:19100"
        if let Some(rest) = line.trim().strip_prefix("device for ") {
            if let Some((name, uri)) = rest.split_once(':') {
                uris.insert(name.trim().to_string(), uri.trim().to_string());
            }
        }
    }

    let mut job_counts: HashMap<String, u32> = HashMap::new();
    for line in lpstat_o.lines() {
        let first = line.split_whitespace().next().unwrap_or("");
        if let Some((qname, _)) = first.rsplit_once('-') {
            *job_counts.entry(qname.to_string()).or_insert(0) += 1;
        }
    }

    let port_hint = local_print_port.to_string();
    let mut printers = Vec::new();
    for line in lpstat_p.lines() {
        let trimmed = line.trim();
        let Some(rest) = trimmed.strip_prefix("printer ") else {
            continue;
        };
        let mut split = rest.splitn(2, ' ');
        let Some(name) = split.next() else {
            continue;
        };
        let status_rest = split.next().unwrap_or("").to_lowercase();
        let is_paused = status_rest.contains("disabled");
        let status_text = if is_paused {
            "队列已暂停".to_string()
        } else if status_rest.contains("printing") {
            "打印中".to_string()
        } else {
            "就绪".to_string()
        };

        let uri = uris.get(name).cloned().unwrap_or_default();
        let uri_low = uri.to_lowercase();
        let is_relay_port = uri_low.contains("127.0.0.1")
            || uri_low.contains("localhost")
            || uri_low.contains(&port_hint);

        printers.push(WindowsPrinterInfo {
            name: name.to_string(),
            port_name: uri,
            driver_name: "macOS CUPS".to_string(),
            is_paused,
            is_relay_port,
            job_count: *job_counts.get(name).unwrap_or(&0),
            status_text,
        });
    }

    printers.sort_by(|a, b| b.is_relay_port.cmp(&a.is_relay_port).then(a.name.cmp(&b.name)));
    printers
}

#[cfg(windows)]
mod imp {
    use super::*;
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use std::ptr::{null, null_mut};
    use windows_sys::Win32::Foundation::{GetLastError, HANDLE, SYSTEMTIME};
    use windows_sys::Win32::Graphics::Printing::{
        ClosePrinter, EnumJobsW, EnumPrintersW, GetPrinterW, OpenPrinterW, SetJobW, SetPrinterW,
        JOB_CONTROL_CANCEL, JOB_CONTROL_DELETE, JOB_CONTROL_PAUSE, JOB_CONTROL_RESUME, JOB_INFO_2W,
        JOB_STATUS_BLOCKED_DEVQ, JOB_STATUS_COMPLETE, JOB_STATUS_DELETED, JOB_STATUS_DELETING,
        JOB_STATUS_ERROR, JOB_STATUS_OFFLINE, JOB_STATUS_PAPEROUT, JOB_STATUS_PAUSED,
        JOB_STATUS_PRINTED, JOB_STATUS_PRINTING, JOB_STATUS_SPOOLING, JOB_STATUS_USER_INTERVENTION,
        PRINTER_ACCESS_ADMINISTER, PRINTER_ACCESS_USE, PRINTER_CONTROL_PAUSE,
        PRINTER_CONTROL_PURGE, PRINTER_CONTROL_RESUME, PRINTER_DEFAULTSW,
        PRINTER_ENUM_CONNECTIONS, PRINTER_ENUM_LOCAL, PRINTER_INFO_2W, PRINTER_STATUS_ERROR,
        PRINTER_STATUS_OFFLINE, PRINTER_STATUS_PAUSED, PRINTER_STATUS_PRINTING,
    };

    fn to_wide(s: &str) -> Vec<u16> {
        OsStr::new(s).encode_wide().chain(Some(0)).collect()
    }

    unsafe fn from_pwstr(ptr: *const u16) -> String {
        if ptr.is_null() {
            return String::new();
        }
        let mut len = 0usize;
        while *ptr.add(len) != 0 {
            len += 1;
        }
        String::from_utf16_lossy(std::slice::from_raw_parts(ptr, len))
    }

    fn format_system_time(st: &SYSTEMTIME) -> String {
        if st.wYear == 0 {
            return String::new();
        }
        if let Some(naive_date) =
            chrono::NaiveDate::from_ymd_opt(st.wYear as i32, st.wMonth as u32, st.wDay as u32)
        {
            if let Some(naive_time) = chrono::NaiveTime::from_hms_opt(
                st.wHour as u32,
                st.wMinute as u32,
                st.wSecond as u32,
            ) {
                let utc = chrono::DateTime::<chrono::Utc>::from_naive_utc_and_offset(
                    chrono::NaiveDateTime::new(naive_date, naive_time),
                    chrono::Utc,
                );
                let local: chrono::DateTime<chrono::Local> = utc.into();
                return local.format("%H:%M:%S").to_string();
            }
        }
        format!("{:02}:{:02}:{:02}", st.wHour, st.wMinute, st.wSecond)
    }

    fn describe_printer_status(status: u32) -> String {
        if status & PRINTER_STATUS_PAUSED != 0 {
            "队列已暂停".to_string()
        } else if status & PRINTER_STATUS_ERROR != 0 {
            "异常".to_string()
        } else if status & PRINTER_STATUS_OFFLINE != 0 {
            "脱机".to_string()
        } else if status & PRINTER_STATUS_PRINTING != 0 {
            "打印中".to_string()
        } else {
            "就绪".to_string()
        }
    }

    fn describe_job_status(flags: u32, custom_status: &str) -> (String, bool, bool, bool) {
        let is_paused = flags & JOB_STATUS_PAUSED != 0;
        let is_printing = flags & (JOB_STATUS_PRINTING | JOB_STATUS_SPOOLING) != 0;
        let is_error = flags
            & (JOB_STATUS_ERROR
                | JOB_STATUS_OFFLINE
                | JOB_STATUS_PAPEROUT
                | JOB_STATUS_BLOCKED_DEVQ
                | JOB_STATUS_USER_INTERVENTION)
            != 0;

        let label = if !custom_status.trim().is_empty() {
            custom_status.trim().to_string()
        } else if flags & JOB_STATUS_DELETING != 0 {
            "正在取消".to_string()
        } else if flags & JOB_STATUS_DELETED != 0 {
            "已删除".to_string()
        } else if is_error {
            if flags & JOB_STATUS_PAPEROUT != 0 {
                "缺纸".to_string()
            } else if flags & JOB_STATUS_OFFLINE != 0 {
                "端口脱机".to_string()
            } else {
                "打印出错".to_string()
            }
        } else if is_paused {
            "已暂停等待".to_string()
        } else if flags & JOB_STATUS_PRINTING != 0 {
            "正在发送打印".to_string()
        } else if flags & JOB_STATUS_SPOOLING != 0 {
            "后台渲染中".to_string()
        } else if flags & (JOB_STATUS_PRINTED | JOB_STATUS_COMPLETE) != 0 {
            "已发送完成".to_string()
        } else {
            "排队等待中".to_string()
        };

        (label, is_paused, is_printing, is_error)
    }

    fn open_printer_handle(name: &str, admin_access: bool) -> Result<HANDLE, String> {
        let mut wide = to_wide(name);
        let mut handle: HANDLE = null_mut();
        let ok = unsafe {
            if admin_access {
                let mut defaults = PRINTER_DEFAULTSW {
                    pDatatype: null_mut(),
                    pDevMode: null_mut(),
                    DesiredAccess: PRINTER_ACCESS_ADMINISTER | PRINTER_ACCESS_USE,
                };
                OpenPrinterW(wide.as_mut_ptr(), &mut handle, &mut defaults)
            } else {
                OpenPrinterW(wide.as_mut_ptr(), &mut handle, null())
            }
        };
        if ok == 0 || handle.is_null() {
            let code = unsafe { GetLastError() };
            return Err(format!("打开打印机 '{name}' 失败 (Win32 错误码 {code})"));
        }
        Ok(handle)
    }

    pub fn list_printers(local_print_port: u16) -> Result<Vec<WindowsPrinterInfo>, String> {
        let flags = PRINTER_ENUM_LOCAL | PRINTER_ENUM_CONNECTIONS;
        let mut needed = 0u32;
        let mut returned = 0u32;
        unsafe {
            EnumPrintersW(flags, null_mut(), 2, null_mut(), 0, &mut needed, &mut returned);
        }
        if needed == 0 {
            return Ok(Vec::new());
        }
        let mut buf = vec![0u8; needed as usize];
        let ok = unsafe {
            EnumPrintersW(
                flags,
                null_mut(),
                2,
                buf.as_mut_ptr(),
                needed,
                &mut needed,
                &mut returned,
            )
        };
        if ok == 0 {
            let code = unsafe { GetLastError() };
            return Err(format!("枚举 Windows 打印机失败 (错误码 {code})"));
        }

        let port_hint = local_print_port.to_string();
        let mut result = Vec::with_capacity(returned as usize);
        let base = buf.as_ptr() as *const PRINTER_INFO_2W;
        for i in 0..returned as usize {
            let info = unsafe { &*base.add(i) };
            let name = unsafe { from_pwstr(info.pPrinterName) };
            let port_name = unsafe { from_pwstr(info.pPortName) };
            let driver_name = unsafe { from_pwstr(info.pDriverName) };
            let port_low = port_name.to_lowercase();
            let is_relay_port = port_low.contains("127.0.0.1")
                || port_low.contains("printer_relay")
                || port_low.contains(&port_hint);

            result.push(WindowsPrinterInfo {
                name,
                port_name,
                driver_name,
                is_paused: info.Status & PRINTER_STATUS_PAUSED != 0,
                is_relay_port,
                job_count: info.cJobs,
                status_text: describe_printer_status(info.Status),
            });
        }
        result.sort_by(|a, b| b.is_relay_port.cmp(&a.is_relay_port).then(a.name.cmp(&b.name)));
        Ok(result)
    }

    pub fn get_queue_snapshot(printer_name: &str) -> QueueSnapshot {
        if printer_name.trim().is_empty() {
            return QueueSnapshot {
                printer_name: String::new(),
                printer_found: false,
                printer_paused: false,
                jobs: Vec::new(),
                error: Some("尚未安装本机远程打印机，请点击一键自动安装".to_string()),
            };
        }

        let handle = match open_printer_handle(printer_name, false) {
            Ok(h) => h,
            Err(err) => {
                return QueueSnapshot {
                    printer_name: printer_name.to_string(),
                    printer_found: false,
                    printer_paused: false,
                    jobs: Vec::new(),
                    error: Some(err),
                };
            }
        };

        let mut printer_paused = false;
        let mut p_needed = 0u32;
        unsafe {
            GetPrinterW(handle, 2, null_mut(), 0, &mut p_needed);
        }
        if p_needed > 0 {
            let mut p_buf = vec![0u8; p_needed as usize];
            let ok = unsafe {
                GetPrinterW(handle, 2, p_buf.as_mut_ptr(), p_needed, &mut p_needed)
            };
            if ok != 0 {
                let pinfo = unsafe { &*(p_buf.as_ptr() as *const PRINTER_INFO_2W) };
                printer_paused = pinfo.Status & PRINTER_STATUS_PAUSED != 0;
            }
        }

        let mut needed = 0u32;
        let mut returned = 0u32;
        unsafe {
            EnumJobsW(handle, 0, 128, 2, null_mut(), 0, &mut needed, &mut returned);
        }

        let mut jobs = Vec::new();
        if needed > 0 {
            let mut buf = vec![0u8; needed as usize];
            let ok = unsafe {
                EnumJobsW(
                    handle,
                    0,
                    128,
                    2,
                    buf.as_mut_ptr(),
                    needed,
                    &mut needed,
                    &mut returned,
                )
            };
            if ok != 0 {
                let base = buf.as_ptr() as *const JOB_INFO_2W;
                for i in 0..returned as usize {
                    let j = unsafe { &*base.add(i) };
                    let doc = unsafe { from_pwstr(j.pDocument) };
                    let user = unsafe { from_pwstr(j.pUserName) };
                    let custom_st = unsafe { from_pwstr(j.pStatus) };
                    let (status_label, is_paused, is_printing, is_error) =
                        describe_job_status(j.Status, &custom_st);
                    jobs.push(WindowsPrintJob {
                        job_id: j.JobId,
                        document_name: if doc.is_empty() {
                            format!("打印任务 #{}", j.JobId)
                        } else {
                            doc
                        },
                        user_name: user,
                        status_flags: j.Status,
                        status_label,
                        is_paused,
                        is_printing,
                        is_error,
                        total_pages: j.TotalPages,
                        pages_printed: j.PagesPrinted,
                        size_bytes: j.Size,
                        position: j.Position,
                        submitted_at: format_system_time(&j.Submitted),
                    });
                }
            }
        }

        unsafe {
            ClosePrinter(handle);
        }

        jobs.sort_by_key(|j| (j.position, j.job_id));

        QueueSnapshot {
            printer_name: printer_name.to_string(),
            printer_found: true,
            printer_paused,
            jobs,
            error: None,
        }
    }

    pub fn control_job(printer_name: &str, job_id: u32, action: &str) -> Result<(), String> {
        let cmd = match action {
            "pause" => JOB_CONTROL_PAUSE,
            "resume" => JOB_CONTROL_RESUME,
            "cancel" => JOB_CONTROL_CANCEL,
            "delete" => JOB_CONTROL_DELETE,
            other => return Err(format!("不支持的任务操作: {other}")),
        };
        let handle = open_printer_handle(printer_name, true)
            .or_else(|_| open_printer_handle(printer_name, false))?;
        let ok = unsafe { SetJobW(handle, job_id, 0, null(), cmd) };
        let err_code = if ok == 0 { unsafe { GetLastError() } } else { 0 };
        unsafe {
            ClosePrinter(handle);
        }
        if ok == 0 {
            return Err(format!("操作任务 #{job_id} 失败 (Win32 错误码 {err_code})"));
        }
        Ok(())
    }

    pub fn control_printer(printer_name: &str, action: &str) -> Result<(), String> {
        let cmd = match action {
            "pause" => PRINTER_CONTROL_PAUSE,
            "resume" => PRINTER_CONTROL_RESUME,
            "purge" => PRINTER_CONTROL_PURGE,
            other => return Err(format!("不支持的打印机操作: {other}")),
        };
        let handle = open_printer_handle(printer_name, true)
            .or_else(|_| open_printer_handle(printer_name, false))?;
        let ok = unsafe { SetPrinterW(handle, 0, null(), cmd) };
        let err_code = if ok == 0 { unsafe { GetLastError() } } else { 0 };
        unsafe {
            ClosePrinter(handle);
        }
        if ok == 0 {
            if err_code == 5 {
                return Err(
                    "权限不足（错误码 5）：暂停/清空整台打印机队列需要以管理员身份运行本程序"
                        .to_string(),
                );
            }
            return Err(format!("控制打印机队列失败 (Win32 错误码 {err_code})"));
        }
        Ok(())
    }
}

#[cfg(not(windows))]
mod imp {
    use super::*;

    fn run_cups_cmd(bin: &str, args: &[&str]) -> Result<String, String> {
        let out = Command::new(bin)
            .env("LC_ALL", "C")
            .args(args)
            .output()
            .map_err(|e| format!("执行 {bin} 失败: {e}"))?;
        if out.status.success() {
            Ok(String::from_utf8_lossy(&out.stdout).into_owned())
        } else {
            let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
            Err(if err.is_empty() {
                format!("{bin} 返回退出码 {:?}", out.status.code())
            } else {
                err
            })
        }
    }

    #[cfg(target_os = "macos")]
    pub fn run_macos_admin_shell(shell_cmd: &str) -> Result<(), String> {
        let escaped = shell_cmd.replace('\\', "\\\\").replace('"', "\\\"");
        let osa = format!("do shell script \"{escaped}\" with administrator privileges");
        let out = Command::new("osascript")
            .args(["-e", &osa])
            .output()
            .map_err(|e| format!("拉起 macOS 管理员授权失败: {e}"))?;
        if out.status.success() {
            Ok(())
        } else {
            let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
            Err(if err.is_empty() {
                "管理员授权已取消或命令执行失败".to_string()
            } else {
                err
            })
        }
    }

    pub fn list_printers(local_print_port: u16) -> Result<Vec<WindowsPrinterInfo>, String> {
        let v_out = run_cups_cmd("lpstat", &["-v"]).unwrap_or_default();
        let p_out = run_cups_cmd("lpstat", &["-p"]).unwrap_or_default();
        let o_out = run_cups_cmd("lpstat", &["-W", "not-completed", "-o"]).unwrap_or_default();
        Ok(parse_cups_printers(&v_out, &p_out, &o_out, local_print_port))
    }

    pub fn get_queue_snapshot(printer_name: &str) -> QueueSnapshot {
        let name = printer_name.trim();
        if name.is_empty() {
            return QueueSnapshot {
                printer_name: String::new(),
                printer_found: false,
                printer_paused: false,
                jobs: Vec::new(),
                error: Some("尚未安装本机远程打印机，请点击一键自动安装".to_string()),
            };
        }

        let p_out = match run_cups_cmd("lpstat", &["-p", name]) {
            Ok(s) => s,
            Err(err) => {
                return QueueSnapshot {
                    printer_name: name.to_string(),
                    printer_found: false,
                    printer_paused: false,
                    jobs: Vec::new(),
                    error: Some(err),
                };
            }
        };

        let printer_paused = p_out.to_lowercase().contains("disabled");

        // Detect held jobs from `lpstat -W not-completed -l -o <name>`
        let mut held_ids = Vec::new();
        if let Ok(detail) = run_cups_cmd("lpstat", &["-W", "not-completed", "-l", "-o", name]) {
            let mut current_id: Option<u32> = None;
            for line in detail.lines() {
                if !line.starts_with(' ') && !line.starts_with('\t') {
                    let tok = line.split_whitespace().next().unwrap_or("");
                    current_id = tok
                        .rsplit_once('-')
                        .and_then(|(_, id_str)| id_str.parse::<u32>().ok());
                } else if line.to_lowercase().contains("held") {
                    if let Some(id) = current_id {
                        held_ids.push(id);
                    }
                }
            }
        }

        let lpq_out = run_cups_cmd("lpq", &["-P", name]).unwrap_or_default();
        let jobs = parse_cups_lpq_output(&lpq_out, &held_ids);

        QueueSnapshot {
            printer_name: name.to_string(),
            printer_found: true,
            printer_paused,
            jobs,
            error: None,
        }
    }

    pub fn control_job(printer_name: &str, job_id: u32, action: &str) -> Result<(), String> {
        let id_str = job_id.to_string();
        match action {
            "pause" => run_cups_cmd("lp", &["-i", &id_str, "-H", "hold"]).map(|_| ()),
            "resume" => run_cups_cmd("lp", &["-i", &id_str, "-H", "resume"]).map(|_| ()),
            "cancel" | "delete" => {
                let full_id = format!("{printer_name}-{job_id}");
                run_cups_cmd("cancel", &[&full_id])
                    .or_else(|_| run_cups_cmd("lprm", &["-P", printer_name, &id_str]))
                    .map(|_| ())
            }
            other => Err(format!("不支持的任务操作: {other}")),
        }
    }

    pub fn control_printer(printer_name: &str, action: &str) -> Result<(), String> {
        let direct_res = match action {
            "pause" => run_cups_cmd("cupsdisable", &[printer_name]).map(|_| ()),
            "resume" => run_cups_cmd("cupsenable", &[printer_name]).map(|_| ()),
            "purge" => run_cups_cmd("cancel", &["-a", printer_name]).map(|_| ()),
            other => return Err(format!("不支持的打印机操作: {other}")),
        };

        #[cfg(target_os = "macos")]
        if direct_res.is_err() {
            let safe = printer_name.replace('\'', "'\\''");
            let cmd = match action {
                "pause" => format!("cupsdisable '{safe}'"),
                "resume" => format!("cupsenable '{safe}'"),
                "purge" => format!("cancel -a '{safe}'"),
                _ => return direct_res,
            };
            return run_macos_admin_shell(&cmd);
        }

        direct_res
    }
}

pub use imp::{control_job, control_printer, get_queue_snapshot, list_printers};

/// List installed printer drivers.
pub fn list_installed_drivers() -> Vec<String> {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let out = Command::new("powershell")
            .creation_flags(CREATE_NO_WINDOW)
            .args([
                "-NoProfile",
                "-Command",
                "Get-PrinterDriver | Select-Object -ExpandProperty Name",
            ])
            .output();
        if let Ok(o) = out {
            return String::from_utf8_lossy(&o.stdout)
                .lines()
                .map(|l| l.trim().to_string())
                .filter(|l| !l.is_empty())
                .collect();
        }
    }
    #[cfg(not(windows))]
    {
        if let Ok(o) = Command::new("lpinfo").env("LC_ALL", "C").args(["-m"]).output() {
            return String::from_utf8_lossy(&o.stdout)
                .lines()
                .filter(|l| {
                    let low = l.to_lowercase();
                    low.contains("brother") || low.contains("generpcl") || low.contains("pcl")
                })
                .take(40)
                .map(|l| l.trim().to_string())
                .collect();
        }
    }
    Vec::new()
}

/// Encode a PowerShell script string as UTF-16LE Base64 for `-EncodedCommand`,
/// eliminating all space/quote/Unicode escaping bugs on Windows paths and printer names.
#[cfg(windows)]
fn encode_ps_utf16le_base64(script: &str) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut bytes = Vec::with_capacity(script.len() * 2);
    for u in script.encode_utf16() {
        bytes.extend_from_slice(&u.to_le_bytes());
    }
    let mut out = String::with_capacity((bytes.len() + 2) / 3 * 4);
    let mut i = 0;
    while i < bytes.len() {
        let b0 = bytes[i] as u32;
        let b1 = if i + 1 < bytes.len() { bytes[i + 1] as u32 } else { 0 };
        let b2 = if i + 2 < bytes.len() { bytes[i + 2] as u32 } else { 0 };
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((triple >> 18) & 0x3F) as usize] as char);
        out.push(TABLE[((triple >> 12) & 0x3F) as usize] as char);
        if i + 1 < bytes.len() {
            out.push(TABLE[((triple >> 6) & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
        if i + 2 < bytes.len() {
            out.push(TABLE[(triple & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
        i += 3;
    }
    out
}

/// Fetch hosted Windows Brother signed driver zip from the Linux relay server over PCR1 channel 0x05.
/// Returns `Ok(None)` if the relay server does not host a driver zip, or on non-Windows platforms.
pub async fn fetch_windows_driver_zip(
    cfg: &crate::config::AppConfig,
) -> Result<Option<std::path::PathBuf>, String> {
    #[cfg(not(windows))]
    {
        let _ = cfg;
        Ok(None)
    }

    #[cfg(windows)]
    {
        use protocol::{read_handshake_status, write_handshake_request, Channel, HandshakeStatus};
        use std::time::Duration;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpStream;
        use tokio::time::timeout;

        const MAX_DRIVER_BYTES: u64 = 256 * 1024 * 1024;
        if cfg.relay_host.trim().is_empty() {
            return Ok(None);
        }

        let addr = format!("{}:{}", cfg.relay_host.trim(), cfg.relay_port);
        let mut stream = timeout(Duration::from_secs(5), TcpStream::connect(&addr))
            .await
            .map_err(|_| format!("连接 Linux 中转器 {addr} 拉取驱动超时"))?
            .map_err(|e| format!("连接 Linux 中转器 {addr} 失败: {e}"))?;
        let _ = stream.set_nodelay(true);

        timeout(
            Duration::from_secs(5),
            write_handshake_request(&mut stream, Channel::WindowsDriver, &cfg.token),
        )
        .await
        .map_err(|_| "驱动通道握手超时".to_string())?
        .map_err(|e| format!("驱动通道握手失败: {e}"))?;

        let status = timeout(Duration::from_secs(5), read_handshake_status(&mut stream))
            .await
            .map_err(|_| "等待 Linux 驱动响应超时".to_string())?
            .map_err(|e| format!("读取驱动通道状态失败: {e}"))?;

        match status {
            HandshakeStatus::Ok => {}
            HandshakeStatus::NotFound => return Ok(None),
            other => return Err(other.message().to_string()),
        }

        let mut len_buf = [0u8; 8];
        timeout(Duration::from_secs(5), stream.read_exact(&mut len_buf))
            .await
            .map_err(|_| "读取驱动包大小超时".to_string())?
            .map_err(|e| format!("读取驱动包大小失败: {e}"))?;
        let expected_len = u64::from_be_bytes(len_buf);
        if expected_len == 0 || expected_len > MAX_DRIVER_BYTES {
            return Err(format!("驱动包大小异常 ({expected_len} 字节)"));
        }

        let out_path = std::env::temp_dir().join("printer-relay-driver-win.zip");
        let _ = tokio::fs::remove_file(&out_path).await;
        let mut file = tokio::fs::File::create(&out_path)
            .await
            .map_err(|e| format!("创建临时驱动文件失败: {e}"))?;

        let mut remaining = expected_len;
        let mut buf = [0u8; 64 * 1024];
        while remaining > 0 {
            let to_read = (remaining as usize).min(buf.len());
            let n = timeout(Duration::from_secs(30), stream.read(&mut buf[..to_read]))
                .await
                .map_err(|_| "下载驱动包超时".to_string())?
                .map_err(|e| format!("接收驱动包中断: {e}"))?;
            if n == 0 {
                let _ = tokio::fs::remove_file(&out_path).await;
                return Err("驱动包传输提前中断，请重试".to_string());
            }
            file.write_all(&buf[..n])
                .await
                .map_err(|e| format!("写入临时驱动文件失败: {e}"))?;
            remaining -= n as u64;
        }
        file.flush()
            .await
            .map_err(|e| format!("保存临时驱动文件失败: {e}"))?;
        Ok(Some(out_path))
    }
}

/// Build `lpadmin` arguments for macOS native AirPrint / IPP Everywhere setup (`-m everywhere`).
pub fn build_macos_ipp_lpadmin_args(
    queue_name: &str,
    local_ipp_port: u16,
    display_desc: &str,
) -> Vec<String> {
    vec![
        "-p".to_string(),
        queue_name.to_string(),
        "-E".to_string(),
        "-v".to_string(),
        format!("ipp://127.0.0.1:{local_ipp_port}/ipp/print"),
        "-D".to_string(),
        display_desc.to_string(),
        "-m".to_string(),
        "everywhere".to_string(),
        "-o".to_string(),
        "printer-is-shared=false".to_string(),
    ]
}

/// Build `lpadmin` arguments for macOS fallback CUPS setup over raw socket 9100.
pub fn build_macos_lpadmin_args(
    queue_name: &str,
    uri: &str,
    display_desc: &str,
    model_id: &str,
) -> Vec<String> {
    vec![
        "-p".to_string(),
        queue_name.to_string(),
        "-E".to_string(),
        "-v".to_string(),
        uri.to_string(),
        "-D".to_string(),
        display_desc.to_string(),
        "-m".to_string(),
        model_id.to_string(),
        "-o".to_string(),
        "printer-is-shared=false".to_string(),
    ]
}

/// Fully automatic one-click printer setup on Windows & macOS:
/// - Windows: installs Brother signed INF (from driver_zip fetched from Linux relay or local resources),
///   falls back to Microsoft PCL6 Class Driver, creates SNMP-disabled 127.0.0.1:<port> port, and registers the printer.
/// - macOS: removes any stale PPD cache and registers native AirPrint / IPP Everywhere
///   (`ipp://127.0.0.1:<ipp_port>/ipp/print -m everywhere`) for full hardware duplex & A4 support,
///   automatically falling back to socket://127.0.0.1:<port> with two-step Option1=True if IPP is unreachable.
pub fn one_click_auto_setup(
    local_port: u16,
    local_ipp_port: u16,
    printer_name: &str,
    resources_dir: Option<&std::path::Path>,
    driver_zip: Option<&std::path::Path>,
) -> Result<String, String> {
    #[cfg(windows)]
    {
        let _ = local_ipp_port;
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;

        let target_printer = if printer_name.trim().is_empty() {
            "Brother DCP-7195DW (远程)".to_string()
        } else {
            printer_name.trim().to_string()
        };
        let safe_printer = target_printer.replace('\'', "''");

        let log_path = std::env::temp_dir().join("printer-relay-setup.log");
        let _ = std::fs::remove_file(&log_path);
        let safe_log = log_path.display().to_string().replace('\'', "''");
        let zip_arg = driver_zip
            .map(|p| format!(" -DriverZip '{}'", p.display().to_string().replace('\'', "''")))
            .unwrap_or_default();

        let inner_script = if let Some(res_dir) = resources_dir {
            let script_path = res_dir.join("setup-printer.ps1");
            if script_path.is_file() {
                let s_path = script_path.display().to_string().replace('\'', "''");
                let r_dir = res_dir.display().to_string().replace('\'', "''");
                format!(
                    "& '{s_path}' -LocalPort {local_port} -PrinterName '{safe_printer}' -ResourceDir '{r_dir}'{zip_arg} -LogFile '{safe_log}'; exit $LASTEXITCODE"
                )
            } else {
                build_inline_pcl6_setup_script(local_port, &safe_printer, &safe_log)
            }
        } else {
            build_inline_pcl6_setup_script(local_port, &safe_printer, &safe_log)
        };

        let encoded_inner = encode_ps_utf16le_base64(&inner_script);
        let launcher = format!(
            "try {{ \
               $p = Start-Process powershell.exe -Verb RunAs -Wait -PassThru -WindowStyle Hidden \
                 -ArgumentList @('-NoProfile','-ExecutionPolicy','Bypass','-EncodedCommand','{encoded_inner}'); \
               exit $p.ExitCode \
             }} catch {{ \
               [Console]::Error.WriteLine($_.Exception.Message); \
               exit 1223 \
             }}"
        );

        let output = Command::new("powershell.exe")
            .creation_flags(CREATE_NO_WINDOW)
            .args(["-NoProfile", "-Command", &launcher])
            .output()
            .map_err(|e| format!("拉起一键安装脚本失败: {e}"))?;

        if !output.status.success() {
            let code = output.status.code().unwrap_or(-1);
            if code == 1223 {
                return Err("已取消管理员授权，未能完成打印机安装".to_string());
            }
            let log_tail = std::fs::read_to_string(&log_path)
                .ok()
                .and_then(|txt| {
                    txt.lines()
                        .rev()
                        .find(|l| !l.trim().is_empty())
                        .map(|l| l.trim().to_string())
                })
                .unwrap_or_else(|| {
                    let se = String::from_utf8_lossy(&output.stderr).trim().to_string();
                    if se.is_empty() {
                        format!("安装脚本退出码 {code}")
                    } else {
                        se
                    }
                });
            return Err(format!("自动安装失败：{log_tail}"));
        }

        let printers = list_printers(local_port).unwrap_or_default();
        if let Some(p) = printers.into_iter().find(|p| p.name == target_printer) {
            return Ok(format!("已自动配置「{}」（驱动：{}）", p.name, p.driver_name));
        }
        Ok(format!("已自动配置打印机「{target_printer}」"))
    }
    #[cfg(not(windows))]
    {
        let _ = (resources_dir, driver_zip);
        let queue_name = if !printer_name.trim().is_empty()
            && printer_name
                .trim()
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        {
            printer_name.trim().to_string()
        } else {
            crate::config::DEFAULT_PRINTER_NAME.to_string()
        };

        // Pick best installed CUPS model: prefer Brother 7195DW / L2550 / Brother -> built-in Generic PCL
        let mut model_id = "drv:///sample.drv/generpcl.ppd".to_string();
        if let Ok(out) = Command::new("lpinfo").env("LC_ALL", "C").args(["-m"]).output() {
            let stdout = String::from_utf8_lossy(&out.stdout);
            let lines: Vec<(&str, String)> = stdout
                .lines()
                .filter_map(|l| {
                    let mut sp = l.trim().splitn(2, ' ');
                    let id = sp.next()?;
                    let desc = sp.next().unwrap_or("").to_lowercase();
                    Some((id, format!("{} {}", id.to_lowercase(), desc)))
                })
                .collect();
            for kw in ["7195dw", "dcp-l2550", "dcp-l2530", "brlaser", "brother"] {
                if let Some((id, _)) = lines.iter().find(|(_, full)| full.contains(kw)) {
                    model_id = (*id).to_string();
                    break;
                }
            }
        }

        let uri = format!("socket://127.0.0.1:{local_port}");
        let display_desc = "Brother DCP-7195DW (远程)";
        let ipp_args = build_macos_ipp_lpadmin_args(&queue_name, local_ipp_port, display_desc);
        let fallback_args = build_macos_lpadmin_args(&queue_name, &uri, display_desc, &model_id);
        let is_generic_pcl = model_id.contains("generpcl.ppd");

        // Remove stale queue first so macOS NSPrintPanel drops any cached PPD without duplex
        let _ = Command::new("lpadmin").args(["-x", &queue_name]).output();

        // 1. Prefer native IPP Everywhere / AirPrint (auto-discovers real Brother duplex/A4/URF capabilities)
        let mut used_ipp = false;
        let mut ok = false;
        if local_ipp_port > 0 {
            if let Ok(o) = Command::new("lpadmin").args(&ipp_args).output() {
                if o.status.success() {
                    used_ipp = true;
                    ok = true;
                }
            }
        }

        // 2. Fallback to raw socket 9100 + two-step lpadmin so PPD DefaultOption1=True is persisted
        if !ok {
            if let Ok(o) = Command::new("lpadmin").args(&fallback_args).output() {
                if o.status.success() {
                    let mut opt_args = vec!["-p", &queue_name, "-o", "PageSize=A4"];
                    if is_generic_pcl {
                        opt_args.extend(["-o", "Option1=True", "-o", "Resolution=600dpi", "-o", "Duplex=None"]);
                    }
                    let _ = Command::new("lpadmin").args(&opt_args).output();
                    ok = true;
                }
            }
        }

        if !ok {
            #[cfg(target_os = "macos")]
            {
                let quote_vec = |v: &[String]| -> String {
                    v.iter()
                        .map(|a| format!("'{}'", a.replace('\'', "'\\''")))
                        .collect::<Vec<_>>()
                        .join(" ")
                };
                let ipp_cmd = quote_vec(&ipp_args);
                let fb_cmd = quote_vec(&fallback_args);
                let fb_opts = if is_generic_pcl {
                    "-o PageSize=A4 -o Option1=True -o Resolution=600dpi -o Duplex=None"
                } else {
                    "-o PageSize=A4"
                };
                let shell_cmd = format!(
                    "lpadmin -x '{queue_name}' 2>/dev/null || true; \
                     if lpadmin {ipp_cmd}; then \
                       cupsaccept '{queue_name}' && cupsenable '{queue_name}'; \
                     else \
                       lpadmin {fb_cmd} && lpadmin -p '{queue_name}' {fb_opts} && cupsaccept '{queue_name}' && cupsenable '{queue_name}'; \
                     fi"
                );
                imp::run_macos_admin_shell(&shell_cmd)?;
                // Inspect resulting device URI to report accurate driver mode
                if let Ok(v) = Command::new("lpstat")
                    .env("LC_ALL", "C")
                    .args(["-v", &queue_name])
                    .output()
                {
                    used_ipp = String::from_utf8_lossy(&v.stdout).contains("ipp://");
                }
            }
            #[cfg(not(target_os = "macos"))]
            {
                return Err("执行 lpadmin 失败，请确认当前用户有 CUPS 管理权限".to_string());
            }
        } else {
            let _ = Command::new("cupsaccept").arg(&queue_name).output();
            let _ = Command::new("cupsenable").arg(&queue_name).output();
        }

        if used_ipp {
            Ok(format!(
                "已自动配置 macOS 原生 AirPrint/IPP 打印机「{display_desc}」（支持自动双面与 A4）"
            ))
        } else {
            Ok(format!(
                "已自动配置 macOS 打印机「{display_desc}」（队列：{queue_name}，驱动：{model_id}）"
            ))
        }
    }
}

#[cfg(windows)]
fn build_inline_pcl6_setup_script(local_port: u16, safe_printer: &str, safe_log: &str) -> String {
    let port_name = format!("PRINTER_RELAY_{local_port}");
    format!(
        "$ErrorActionPreference='Stop'; \
         try {{ \
           [string]$drv = 'Brother DCP-7195DW Printer'; \
           if (-not (Get-PrinterDriver -Name $drv -ErrorAction SilentlyContinue)) {{ \
             $drv = 'Microsoft PCL6 Class Driver'; \
             if (-not (Get-PrinterDriver -Name $drv -ErrorAction SilentlyContinue)) {{ Add-PrinterDriver -Name $drv }}; \
           }}; \
           if (-not (Get-PrinterPort -Name '{port_name}' -ErrorAction SilentlyContinue)) {{ \
             Add-PrinterPort -Name '{port_name}' -PrinterHostAddress '127.0.0.1' -PortNumber {local_port}; \
           }}; \
           Set-ItemProperty -Path 'HKLM:\\SYSTEM\\CurrentControlSet\\Control\\Print\\Monitors\\Standard TCP/IP Port\\Ports\\{port_name}' -Name 'SNMP Enabled' -Value 0 -ErrorAction SilentlyContinue; \
           if (-not (Get-Printer -Name '{safe_printer}' -ErrorAction SilentlyContinue)) {{ \
             Add-Printer -Name '{safe_printer}' -DriverName $drv -PortName '{port_name}'; \
           }} else {{ \
             Set-Printer -Name '{safe_printer}' -DriverName $drv -PortName '{port_name}'; \
           }}; \
           exit 0 \
         }} catch {{ \
           Set-Content -Path '{safe_log}' -Value $_.Exception.Message -Encoding UTF8; \
           exit 1 \
         }}"
    )
}

/// Create Standard TCP/IP port 127.0.0.1:<port> with SNMP disabled (Windows) or invoke one-click CUPS setup (macOS).
pub fn setup_local_tcp_port(
    local_port: u16,
    printer_name: Option<&str>,
    driver_name: Option<&str>,
) -> Result<String, String> {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;

        let port_name = format!("PRINTER_RELAY_{local_port}");
        let mut script = format!(
            "$ErrorActionPreference='Stop'; \
             if (-not (Get-PrinterPort -Name '{port_name}' -ErrorAction SilentlyContinue)) {{ \
               Add-PrinterPort -Name '{port_name}' -PrinterHostAddress '127.0.0.1' -PortNumber {local_port}; \
             }}; \
             Set-ItemProperty -Path 'HKLM:\\SYSTEM\\CurrentControlSet\\Control\\Print\\Monitors\\Standard TCP/IP Port\\Ports\\{port_name}' -Name 'SNMP Enabled' -Value 0 -ErrorAction SilentlyContinue; "
        );

        if let (Some(pname), Some(dname)) = (printer_name, driver_name) {
            let safe_p = pname.replace('\'', "''");
            let safe_d = dname.replace('\'', "''");
            if !safe_p.trim().is_empty() && !safe_d.trim().is_empty() {
                script.push_str(&format!(
                    "if (-not (Get-Printer -Name '{safe_p}' -ErrorAction SilentlyContinue)) {{ \
                       Add-Printer -Name '{safe_p}' -DriverName '{safe_d}' -PortName '{port_name}'; \
                     }} else {{ \
                       Set-Printer -Name '{safe_p}' -DriverName '{safe_d}' -PortName '{port_name}'; \
                     }}; "
                ));
            }
        }

        let encoded = encode_ps_utf16le_base64(&script);
        let ps_launcher = format!(
            "$p = Start-Process powershell.exe -Verb RunAs -Wait -PassThru -WindowStyle Hidden -ArgumentList @('-NoProfile','-ExecutionPolicy','Bypass','-EncodedCommand','{encoded}'); exit $p.ExitCode"
        );
        let status = Command::new("powershell.exe")
            .creation_flags(CREATE_NO_WINDOW)
            .args(["-NoProfile", "-Command", &ps_launcher])
            .status()
            .map_err(|e| format!("拉起提权 PowerShell 失败: {e}"))?;

        if !status.success() {
            return Err("端口创建被取消或执行失败（请确认在 UAC 弹窗点击了“是”）".to_string());
        }
        Ok(port_name)
    }
    #[cfg(not(windows))]
    {
        let _ = driver_name;
        one_click_auto_setup(local_port, 19631, printer_name.unwrap_or(""), None, None)
    }
}

pub fn open_windows_queue_window(printer_name: &str) -> Result<(), String> {
    #[cfg(windows)]
    {
        if printer_name.trim().is_empty() {
            return Err("请先安装或选择一台本机打印机".to_string());
        }
        Command::new("rundll32")
            .args(["printui.dll,PrintUIEntry", "/o", "/n", printer_name])
            .spawn()
            .map_err(|e| format!("无法打开系统打印队列: {e}"))?;
        Ok(())
    }
    #[cfg(target_os = "macos")]
    {
        let _ = printer_name;
        // Open macOS Print Center (Sonoma+) or fall back to System Settings Printers pane
        let ok = Command::new("open")
            .args(["-a", "Print Center"])
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        if !ok {
            Command::new("open")
                .arg("x-apple.systempreferences:com.apple.Print-Scan-Settings.extension")
                .spawn()
                .map_err(|e| format!("无法打开 macOS 打印机设置: {e}"))?;
        }
        Ok(())
    }
    #[cfg(all(not(windows), not(target_os = "macos")))]
    {
        let _ = printer_name;
        Err("当前系统暂不支持直接唤起系统队列窗口".to_string())
    }
}

pub fn open_add_printer_wizard() -> Result<(), String> {
    #[cfg(windows)]
    {
        Command::new("rundll32")
            .args(["printui.dll,PrintUIEntry", "/il"])
            .spawn()
            .map_err(|e| format!("无法打开添加打印机向导: {e}"))?;
        Ok(())
    }
    #[cfg(target_os = "macos")]
    {
        Command::new("open")
            .arg("x-apple.systempreferences:com.apple.Print-Scan-Settings.extension")
            .spawn()
            .map_err(|e| format!("无法打开 macOS 打印机与扫描仪设置: {e}"))?;
        Ok(())
    }
    #[cfg(all(not(windows), not(target_os = "macos")))]
    {
        Err("仅支持 Windows 与 macOS".to_string())
    }
}

pub fn open_url_in_browser(url: &str) -> Result<(), String> {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        Command::new("cmd")
            .creation_flags(CREATE_NO_WINDOW)
            .args(["/C", "start", "", url])
            .spawn()
            .map_err(|e| format!("打开浏览器失败: {e}"))?;
        Ok(())
    }
    #[cfg(target_os = "macos")]
    {
        Command::new("open")
            .arg(url)
            .spawn()
            .map_err(|e| format!("打开浏览器失败: {e}"))?;
        Ok(())
    }
    #[cfg(all(not(windows), not(target_os = "macos")))]
    {
        Command::new("xdg-open")
            .arg(url)
            .spawn()
            .map_err(|e| format!("打开浏览器失败: {e}"))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_macos_cups_lpq_and_lpstat() {
        let lpq = "\
Brother_DCP7195DW_Remote is ready and printing
Rank    Owner   Job     File(s)                         Total Size
active  alice   42      2026 年度合同.pdf                184320 bytes
1st     alice   43      财务报表.xlsx                    51200 bytes
";
        let jobs = parse_cups_lpq_output(lpq, &[43]);
        assert_eq!(jobs.len(), 2);
        assert_eq!(jobs[0].job_id, 42);
        assert_eq!(jobs[0].document_name, "2026 年度合同.pdf");
        assert!(jobs[0].is_printing);
        assert_eq!(jobs[0].size_bytes, 184320);
        assert_eq!(jobs[1].job_id, 43);
        assert!(jobs[1].is_paused);
        assert_eq!(jobs[1].status_label, "已暂停等待");

        let v = "device for Brother_DCP7195DW_Remote: socket://127.0.0.1:19100\n";
        let p = "printer Brother_DCP7195DW_Remote is idle.  enabled since Thu Dec 31\n";
        let o = "Brother_DCP7195DW_Remote-42 alice 184320 Thu Dec 31\n";
        let printers = parse_cups_printers(v, p, o, 19100);
        assert_eq!(printers.len(), 1);
        assert!(printers[0].is_relay_port);
        assert_eq!(printers[0].job_count, 1);
        assert!(!printers[0].is_paused);
    }

    #[test]
    fn builds_macos_native_ipp_and_fallback_args() {
        let ipp = build_macos_ipp_lpadmin_args(
            "Brother_DCP7195DW_Remote",
            19631,
            "Brother DCP-7195DW (远程)",
        );
        assert!(ipp.contains(&"ipp://127.0.0.1:19631/ipp/print".to_string()));
        assert!(ipp.contains(&"everywhere".to_string()));

        let fallback = build_macos_lpadmin_args(
            "Brother_DCP7195DW_Remote",
            "socket://127.0.0.1:19100",
            "Brother DCP-7195DW (远程)",
            "drv:///sample.drv/generpcl.ppd",
        );
        assert!(fallback.contains(&"socket://127.0.0.1:19100".to_string()));
        assert!(fallback.contains(&"drv:///sample.drv/generpcl.ppd".to_string()));
    }
}
