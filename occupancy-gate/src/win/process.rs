//! テスト用の常駐のプロセスが生きているか。

use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_TIMEOUT};
use windows::Win32::System::Threading::{OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject};

/// 開いたプロセスの印。落とすと閉じる。
pub struct Process(HANDLE);

impl Process {
    /// プロセスの番号で開く。無ければ None。
    pub fn open(pid: u32) -> Option<Self> {
        unsafe { OpenProcess(PROCESS_SYNCHRONIZE, false, pid) }
            .ok()
            .map(Process)
    }

    /// まだ終わっていないか（待たずに調べる）。番号が使い回されても、開いた印は元のプロセスを指す。
    pub fn alive(&self) -> bool {
        let r = unsafe { WaitForSingleObject(self.0, 0) };
        r == WAIT_TIMEOUT
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        let _ = unsafe { CloseHandle(self.0) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 動いているプロセスと_終わったプロセスを見分ける() {
        let me = Process::open(std::process::id()).expect("自分は開ける");
        assert!(me.alive());
        let mut child = std::process::Command::new("cmd")
            .args(["/C", "exit 0"])
            .spawn()
            .unwrap();
        let p = Process::open(child.id()).expect("子を開ける");
        child.wait().unwrap();
        assert!(!p.alive(), "終わった子は生きていない");
    }
}
