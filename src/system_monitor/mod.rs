//! 시스템 모니터: 기계 전체 CPU·RAM·디스크 IO·디스크 용량·네트워크와 그중 인스턴스 몫.
//!
//! 표본은 클라이언트가 `/api/system/metrics`를 부를 때만 뜬다(백그라운드 루프 없음).
//! 인스턴스 몫은 추적 중인 PID와 그 자손 프로세스를 합친 값이다.
//! - 디스크 IO: 전체는 OS의 물리 디스크 카운터로 잰다(`physical_io`). 프로세스 IO 카운터는 캐시에서
//!   읽은 것까지 세서 실제 디스크와 수십 배 어긋나므로 전체를 인스턴스별로 나누지 않는다.
//!   인스턴스의 `disk_*_bps`는 그 프로세스들이 요청한 IO(캐시 포함)다. 요약 요청은 물리 카운터가 있으면
//!   프로세스 IO 카운터를 읽지 않아 이 값이 0이다.
//! - 물리 카운터를 한 번 못 읽으면 직전 값을 다시 쓴다(`STALE_AFTER`까지). 프로세스 합으로 바꾸면 그래프가 튄다.
//! - 네트워크: 프로세스별 값을 싸게 얻을 길이 없어 `network`는 기계 전체, `adapters`는 어댑터별만 준다. 서버·포트별 값은
//!   고급 옵션(`net_trace`, Windows ETW)이 켜져 있고 펼친 화면을 볼 때만 `net_trace`와 인스턴스의 `net_*_bps`에 담긴다.
//! - CPU 클럭·온도, RAM 클럭, GPU, 디스크 회전 속도는 `hardware`가 OS 기본 값으로 읽는다 (못 읽으면 None).
//! - 디스크 용량의 인스턴스 몫은 폴더 크기를 따로 훑어 10분 동안 재사용한다. 요약만 보는 요청은 훑지 않는다.
//! - 요청이 `IDLE_DROP_AFTER` 동안 없으면 표본기(프로세스 목록 포함)를 버린다. 다음 요청 때 새로 만든다.

use serde::Serialize;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use sysinfo::{Disks, Networks, Pid, ProcessRefreshKind, ProcessesToUpdate, System};

mod hardware;
pub mod net_trace;
mod physical_io;
use hardware::Hardware;
use net_trace::{NetTrace, NetTraceMetrics, PortTraffic};
use physical_io::PhysicalIo;

/// 이보다 잦은 요청은 직전 표본을 그대로 준다 (여러 클라이언트가 함께 봐도 표본은 하나)
const MIN_SAMPLE_INTERVAL: Duration = Duration::from_millis(900);
/// 직전 표본이 이보다 오래됐으면 짧은 간격으로 두 번 떠서 "지금" 값을 만든다
const STALE_AFTER: Duration = Duration::from_secs(10);
/// 인스턴스 폴더 크기 재사용 시간 (월드·백업 폴더는 파일이 수만 개라 자주 훑지 않는다)
const DIR_SIZE_TTL: Duration = Duration::from_secs(600);
/// 디스크 목록 갱신 간격
const DISK_LIST_TTL: Duration = Duration::from_secs(60);
/// 요청이 이만큼 없으면 표본기를 버린다 (아무도 안 보는데 프로세스 목록을 들고 있지 않게)
const IDLE_DROP_AFTER: Duration = Duration::from_secs(180);

/// 핸들러가 supervisor에서 복사해 넘기는 인스턴스 정보
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstanceRoot {
    pub id: String,
    pub name: String,
    pub pid: Option<u32>,
    pub dirs: Vec<PathBuf>,
    /// 밖에 여는 포트 (`port_check::public_ports`). 포트별 네트워크 표의 줄이 된다
    pub ports: Vec<crate::port_check::PublicPort>,
}

#[derive(Debug, Clone, Serialize)]
pub struct MetricsSnapshot {
    pub sampled_at_ms: u64,
    /// 비율(초당 바이트, CPU %)을 잰 구간 길이
    pub window_ms: u64,
    pub cpu: CpuMetrics,
    pub memory: MemoryMetrics,
    pub disk_io: DiskIoMetrics,
    pub network: NetworkMetrics,
    pub disks: Vec<DiskMetrics>,
    pub instances: Vec<InstanceMetrics>,
    /// 포트·서버별 네트워크 (고급 옵션)
    pub net_trace: NetTraceMetrics,
    /// 화면에서 고를 수 있는 모든 디스크 (`disks`는 서버·데이터 폴더가 있는 디스크만)
    pub volumes: Vec<VolumeMetrics>,
    /// 네트워크 어댑터마다 (루프백 제외, 이름순)
    pub adapters: Vec<AdapterMetrics>,
    /// 잴 수 있는 GPU (없으면 빈 목록). GPU를 묻지 않은 요청(`?gpu=true` 없음)은 null
    pub gpus: Option<Vec<GpuMetrics>>,
}

impl MetricsSnapshot {
    /// 요약에서도 전체 디스크 전송률은 유지한다. 다음 상세 요청을 위해 캐시 원본은 그대로 둔다.
    fn for_request(mut self, measure_dirs: bool, gpu: bool, net_enabled: bool) -> Self {
        if !gpu {
            self.gpus = None;
        }
        if !measure_dirs {
            if net_enabled {
                self.net_trace = NetTraceMetrics::status("idle");
            }
            let physical = self.disk_io.source == "physical";
            for instance in &mut self.instances {
                if physical {
                    instance.disk_read_bps = 0;
                    instance.disk_write_bps = 0;
                }
                instance.net_rx_bps = None;
                instance.net_tx_bps = None;
            }
        }
        self
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct CpuMetrics {
    pub cores: usize,
    /// 기계 전체 사용률 (0~100). 유휴 = 100 - total_percent
    pub total_percent: f32,
    /// 인스턴스가 아닌 프로세스 몫
    pub others_percent: f32,
    /// 지금 클럭 (못 재면 None)
    pub clock_mhz: Option<u32>,
    /// CPU 온도 (OS가 기본으로 주는 값, 못 재면 None)
    pub temp_c: Option<f32>,
}

#[derive(Debug, Clone, Serialize)]
pub struct MemoryMetrics {
    pub total_bytes: u64,
    pub used_bytes: u64,
    pub others_bytes: u64,
    /// RAM 설정 속도 (MT/s, 못 재면 None)
    pub clock_mhz: Option<u32>,
}

#[derive(Debug, Clone, Serialize)]
pub struct DiskIoMetrics {
    pub read_bps: u64,
    pub write_bps: u64,
    /// "physical": OS 물리 디스크 카운터. "process": 그걸 못 읽어 프로세스 IO 합(캐시 포함)을 대신 쓴 값
    pub source: &'static str,
    /// 전체를 인스턴스별로 나누지 않는다 (항상 false)
    pub per_instance: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct NetworkMetrics {
    pub rx_bps: u64,
    pub tx_bps: u64,
    /// 인스턴스별 네트워크는 아직 못 잰다 (항상 false)
    pub per_instance: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct DiskMetrics {
    pub mount: String,
    pub total_bytes: u64,
    pub available_bytes: u64,
    /// 사용 중 - 인스턴스 폴더 합
    pub others_bytes: u64,
    pub instances: Vec<DiskShare>,
    /// 인스턴스 폴더 크기를 잰 시각 (아직 못 쟀으면 None)
    pub sizes_at_ms: Option<u64>,
}

#[derive(Debug, Clone, Serialize)]
pub struct VolumeMetrics {
    pub mount: String,
    pub name: String,
    /// "ssd" | "hdd" | "unknown"
    pub kind: &'static str,
    pub total_bytes: u64,
    pub available_bytes: u64,
    /// 회전 속도 (SSD는 0, 모르면 None)
    pub rpm: Option<u32>,
}

#[derive(Debug, Clone, Serialize)]
pub struct AdapterMetrics {
    pub name: String,
    pub rx_bps: u64,
    pub tx_bps: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct GpuMetrics {
    pub name: Option<String>,
    pub util_percent: Option<f32>,
    pub clock_mhz: Option<u32>,
    pub temp_c: Option<f32>,
}

#[derive(Debug, Clone, Serialize)]
pub struct DiskShare {
    pub id: String,
    pub bytes: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct InstanceMetrics {
    pub id: String,
    pub name: String,
    pub running: bool,
    pub process_count: usize,
    /// 기계 전체 기준 (0~100)
    pub cpu_percent: f32,
    pub memory_bytes: u64,
    /// 프로세스가 요청한 IO (캐시에서 읽은 것 포함). 실제 디스크 IO의 몫이 아니다
    pub disk_read_bps: u64,
    pub disk_write_bps: u64,
    /// 이 서버 프로세스들이 받고 보낸 양 (`net_trace.status`가 "on"일 때만)
    pub net_rx_bps: Option<u64>,
    pub net_tx_bps: Option<u64>,
}

/// 프로세스 하나의 이번 구간 값 (sysinfo와 분리해 시험할 수 있게)
#[derive(Debug, Clone, Default)]
struct ProcSample {
    parent: Option<u32>,
    /// 코어 하나 기준 % (sysinfo 관례)
    cpu: f32,
    memory: u64,
    read: u64,
    written: u64,
}

#[derive(Debug, Clone, Default, PartialEq)]
struct Usage {
    processes: usize,
    cpu: f32,
    memory: u64,
    read: u64,
    written: u64,
}

impl Usage {
    fn add(&mut self, p: &ProcSample) {
        self.processes += 1;
        self.cpu += p.cpu;
        self.memory += p.memory;
        self.read += p.read;
        self.written += p.written;
    }
}

/// 각 프로세스를 조상 중 가장 가까운 인스턴스 PID에 붙인다. None은 어느 인스턴스에도 속하지 않는다.
fn attribute<'a>(
    procs: &HashMap<u32, ProcSample>,
    roots: &[(&'a str, u32)],
) -> (HashMap<&'a str, Usage>, Usage, HashMap<u32, Option<&'a str>>) {
    use std::collections::hash_map::Entry;

    let mut others = Usage::default();
    if roots.is_empty() {
        for sample in procs.values() {
            others.add(sample);
        }
        return (HashMap::new(), others, HashMap::new());
    }

    let mut owner = HashMap::with_capacity(procs.len());
    let mut by_instance = HashMap::with_capacity(roots.len());
    for &(id, pid) in roots {
        if procs.contains_key(&pid) {
            owner.insert(pid, Some(id));
        }
        by_instance.insert(id, Usage::default());
    }

    let mut chain = Vec::new();
    for (&pid, sample) in procs {
        chain.clear();
        let mut cur = Some(pid);
        let found = loop {
            let Some(p) = cur else { break None };
            // 올라갈 때 임시로 None을 남기면 부모가 고리를 이뤄도 같은 PID에서 멈춘다.
            match owner.entry(p) {
                Entry::Occupied(entry) => break *entry.get(),
                Entry::Vacant(entry) => entry.insert(None),
            };
            chain.push(p);
            cur = procs.get(&p).and_then(|s| s.parent);
        };
        if let Some(id) = found {
            for &p in &chain {
                owner.insert(p, Some(id));
            }
            by_instance.entry(id).or_default().add(sample);
        } else {
            others.add(sample);
        }
    }
    (by_instance, others, owner)
}

/// `path`가 들어 있는 마운트 지점 (가장 긴 접두어)
pub(crate) fn mount_for<'a>(path: &Path, mounts: &'a [String]) -> Option<&'a str> {
    let norm = |p: &str| {
        let mut s = p.replace('\\', "/").to_lowercase();
        if !s.ends_with('/') {
            s.push('/');
        }
        s
    };
    let target = norm(&path.to_string_lossy());
    mounts
        .iter()
        .filter(|m| target.starts_with(&norm(m)))
        .max_by_key(|m| m.len())
        .map(|m| m.as_str())
}

/// 겹친 폴더는 바깥 것만 남긴다 (두 번 세지 않게)
fn outermost(dirs: &[PathBuf]) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::new();
    for d in dirs {
        if out.iter().any(|o| d.starts_with(o)) {
            continue;
        }
        out.retain(|o| !o.starts_with(d));
        out.push(d.clone());
    }
    out
}

/// 인스턴스마다 폴더 크기를 잰다. 여러 인스턴스가 같은 폴더를 쓰면 한 번만 재고 값을 나눠 준다
fn measure_dirs_once(jobs: Vec<(String, Vec<PathBuf>)>, mut size_of: impl FnMut(&Path) -> u64) -> HashMap<String, Vec<(PathBuf, u64)>> {
    let mut measured: HashMap<PathBuf, u64> = HashMap::new();
    jobs.into_iter()
        .map(|(id, dirs)| {
            let sizes = dirs.into_iter().map(|d| {
                let size = *measured.entry(d.clone()).or_insert_with(|| size_of(&d));
                (d, size)
            });
            (id, sizes.collect())
        })
        .collect()
}

/// PC 전체 물리 메모리(바이트). 실행 중에 바뀌지 않으므로 한 번만 잰다. 읽지 못하면 None
pub fn host_memory_bytes() -> Option<u64> {
    static TOTAL: std::sync::OnceLock<Option<u64>> = std::sync::OnceLock::new();
    *TOTAL.get_or_init(|| {
        let mut sys = System::new().ok()?;
        sys.refresh_memory();
        Some(sys.total_memory()).filter(|&total| total > 0)
    })
}

fn per_sec(bytes: u64, window: Duration) -> u64 {
    let secs = window.as_secs_f64();
    if secs <= 0.0 {
        0
    } else {
        (bytes as f64 / secs) as u64
    }
}

struct CachedSample {
    at: Instant,
    roots: Vec<InstanceRoot>,
    extra_dirs: Vec<PathBuf>,
    snapshot: MetricsSnapshot,
}

struct Sampler {
    system: System,
    networks: Networks,
    disks: Disks,
    disks_listed_at: Option<Instant>,
    last_refresh: Option<Instant>,
    last: Option<CachedSample>,
    physical_io: PhysicalIo,
    /// 마지막으로 잰 실제 디스크 (잰 시각, (읽기, 쓰기) 초당 바이트)
    physical_rates: Option<(Instant, (u64, u64))>,
    /// 마지막 갱신이 프로세스 IO 카운터를 읽었는지
    proc_io: bool,
    last_request: Instant,
    hardware: Hardware,
    /// 마지막으로 읽은 하드웨어 값 (표본마다 새로 읽는다)
    hw: hardware::Reading,
}

/// 물리 카운터를 못 읽으면 직전 값을 다시 쓴다. 마지막으로 읽은 지 `STALE_AFTER`가 지났으면 없는 것으로 본다
fn carry_physical(
    prev: Option<(Instant, (u64, u64))>,
    new: Option<(u64, u64)>,
    now: Instant,
) -> Option<(Instant, (u64, u64))> {
    match new {
        Some(rates) => Some((now, rates)),
        None => prev.filter(|(at, _)| now.duration_since(*at) <= STALE_AFTER),
    }
}

/// 마지막 요청 뒤 `idle`이 지났으면 표본기를 버린다. 남겼으면 다시 볼 때까지 기다릴 시간을 준다
fn drop_if_idle(sampler: &Mutex<Option<Sampler>>, idle: Duration) -> Option<Duration> {
    let mut guard = sampler.lock().unwrap_or_else(|e| e.into_inner());
    let since = guard.as_ref()?.last_request.elapsed();
    if since >= idle {
        *guard = None;
        return None;
    }
    Some(idle - since)
}

#[derive(Default)]
struct DirSizes {
    measured_at: Option<(Instant, u64)>,
    running: bool,
    /// 인스턴스 id → (폴더, 바이트)
    sizes: HashMap<String, Vec<(PathBuf, u64)>>,
}

/// IPC 상태에 붙는 모니터. 복제해도 같은 표본을 나눠 쓴다.
#[derive(Clone)]
pub struct SystemMonitor {
    sampler: Arc<Mutex<Option<Sampler>>>,
    dir_sizes: Arc<Mutex<DirSizes>>,
    net: NetTrace,
    /// 포트·서버별 네트워크 옵션 (설정 `systemMonitorNetTrace`)
    net_enabled: Arc<std::sync::atomic::AtomicBool>,
}

impl Default for SystemMonitor {
    fn default() -> Self {
        Self::new()
    }
}

impl SystemMonitor {
    pub fn new() -> Self {
        // sysinfo 초기화는 첫 요청 때 한다: 아무도 안 보면 비용이 없다
        Self {
            sampler: Arc::new(Mutex::new(None)),
            dir_sizes: Arc::new(Mutex::new(DirSizes::default())),
            net: NetTrace::default(),
            net_enabled: Arc::default(),
        }
    }

    /// 포트·서버별 네트워크 옵션을 맞춘다. 끄면 다음 표본 때 세션을 닫는다
    pub fn set_net_trace(&self, enabled: bool) {
        // 바뀌면 직전 표본(짧게 재사용한다)을 버린다: 켠 직후 응답이 옛 상태("off")로 오지 않게
        if self.net_enabled.swap(enabled, std::sync::atomic::Ordering::Relaxed) != enabled
            && let Some(sampler) = self.sampler.lock().unwrap_or_else(|e| e.into_inner()).as_mut()
        {
            sampler.last = None;
        }
    }

    /// 권한을 바꾼 뒤: 다음 펼친 요청에서 바로 세션을 다시 열어 본다
    pub fn net_trace_retry(&self) {
        self.net.forget_failure();
    }

    /// 데몬을 끌 때·권한을 거둘 때: 열린 ETW 세션은 시스템 전체 이름이라 프로세스가 끝나도 남는다
    pub fn stop_net_trace(&self) {
        self.net.stop();
        if let Some(sampler) = self.sampler.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
            sampler.last = None;
        }
    }

    /// 표본을 뜬다. 동기 시스템 콜이므로 `spawn_blocking` 안에서 부른다.
    /// `measure_dirs`가 false면(요약만 보는 화면) 폴더 크기를 새로 재지 않고 마지막 값을 쓴다.
    /// `gpu`가 false면 GPU를 읽지 않는다(`gpus`는 null). 화면에서 GPU를 골랐을 때만 NVIDIA 라이브러리를 올린다
    pub fn sample(&self, roots: &[InstanceRoot], extra_dirs: &[PathBuf], measure_dirs: bool, gpu: bool) -> MetricsSnapshot {
        if measure_dirs {
            self.refresh_dir_sizes_if_stale(roots);
        }
        let mut guard = self.sampler.lock().unwrap_or_else(|e| e.into_inner());
        if guard.is_none() {
            self.spawn_idle_reaper();
        }
        let sampler = guard.get_or_insert_with(|| Sampler {
            // sysinfo 0.40부터 생성이 Result다. Err는 sysinfo가 지원하지 않는 OS뿐이다(Windows·Linux·macOS는 늘 Ok)
            system: System::new().expect("sysinfo supports this OS"),
            networks: Networks::new_with_refreshed_list().expect("sysinfo supports this OS"),
            disks: Disks::new().expect("sysinfo supports this OS"),
            disks_listed_at: None,
            physical_io: PhysicalIo::new(),
            physical_rates: None,
            proc_io: false,
            last_request: Instant::now(),
            last_refresh: None,
            last: None,
            hardware: Hardware::new(),
            hw: hardware::Reading::default(),
        });
        sampler.last_request = Instant::now();
        // 인스턴스 IO 몫은 펼친 화면에서만, 전체 디스크 IO를 프로세스 합으로 낼 때는 늘 필요하다
        let want_io = measure_dirs || sampler.physical_rates.is_none();
        let net_enabled = self.net_enabled.load(std::sync::atomic::Ordering::Relaxed);
        // 서버를 켜고 끄거나 측정 대상이 바뀐 직후에는 이전 서버의 사용량을 돌려주지 않는다.
        if let Some(last) = &mut sampler.last
            && last.at.elapsed() < MIN_SAMPLE_INTERVAL
            && (sampler.proc_io || !want_io)
            && (last.snapshot.gpus.is_some() || !gpu)
            && !(measure_dirs && net_enabled && last.snapshot.net_trace.status == "idle")
            && last.roots == roots
        {
            // 폴더 측정이 끝났거나 릴레이와 앱이 다른 디스크를 요청하면 디스크 표만 다시 만든다.
            let sizes = self.dir_sizes.lock().unwrap_or_else(|e| e.into_inner());
            let measured_at = sizes.measured_at.map(|(_, ms)| ms);
            if last.extra_dirs != extra_dirs || last.snapshot.disks.first().is_some_and(|d| d.sizes_at_ms != measured_at) {
                last.snapshot.disks = build_disks(&sampler.disks, roots, extra_dirs, &sizes);
                last.extra_dirs = extra_dirs.to_vec();
            }
            drop(sizes);
            return last.snapshot.clone().for_request(measure_dirs, gpu, net_enabled);
        }
        // 프로세스 IO는 직전에 읽은 때부터의 차이라, 건너뛴 뒤 처음 읽을 때도 구간을 새로 만든다
        let fresh = sampler.last_refresh.is_none_or(|t| t.elapsed() > STALE_AFTER) || (want_io && !sampler.proc_io);
        if fresh {
            // 비율은 두 번 뜬 차이로 구한다: 오래 쉬었으면 짧은 구간을 새로 만든다
            Self::refresh(sampler, want_io);
            std::thread::sleep(sysinfo::MINIMUM_CPU_UPDATE_INTERVAL.max(Duration::from_millis(250)));
        }
        let window = sampler.last_refresh.map(|t| t.elapsed()).unwrap_or_default();
        Self::refresh(sampler, want_io);
        if sampler.disks_listed_at.is_none_or(|t| t.elapsed() > DISK_LIST_TTL) {
            sampler.disks.refresh(true);
            sampler.disks_listed_at = Some(Instant::now());
        } else {
            sampler.disks.iter_mut().for_each(|disk| {
                disk.refresh();
            });
        }
        sampler.hw = sampler.hardware.read(&sampler.system, gpu);
        let sizes = self.dir_sizes.lock().unwrap_or_else(|e| e.into_inner());
        let net = self.net.take(net_enabled, measure_dirs);
        let snap = build_snapshot(sampler, roots, extra_dirs, &sizes, window, net);
        drop(sizes);
        sampler.last = Some(CachedSample {
            at: Instant::now(),
            roots: roots.to_vec(),
            extra_dirs: extra_dirs.to_vec(),
            snapshot: snap.clone(),
        });
        snap.for_request(measure_dirs, gpu, net_enabled)
    }

    fn refresh(sampler: &mut Sampler, want_io: bool) {
        sampler.system.refresh_cpu_usage();
        sampler.system.refresh_memory();
        // Windows는 클럭을 PDH로 읽는다 (sysinfo 값은 정격 클럭이다)
        #[cfg(not(windows))]
        sampler.system.refresh_cpu_frequency();
        sampler.physical_rates = carry_physical(sampler.physical_rates, sampler.physical_io.refresh(), Instant::now());
        // 프로세스 IO 카운터는 프로세스마다 따로 읽는다: 쓸 데가 없으면 건너뛴다
        let with_io = want_io || sampler.physical_rates.is_none();
        // 스레드는 프로세스로 세지 않으므로 목록에 올리지 않는다 (리눅스는 스레드마다 /proc를 더 읽는다)
        let kind = ProcessRefreshKind::nothing().with_cpu().with_memory().without_tasks();
        sampler.system.refresh_processes_specifics(ProcessesToUpdate::All, true, if with_io { kind.with_disk_usage() } else { kind });
        sampler.proc_io = with_io;
        sampler.networks.refresh(true);
        sampler.last_refresh = Some(Instant::now());
    }

    /// 표본기를 만들 때 하나 띄운다. 표본기를 버리거나 모니터가 사라지면 끝난다
    fn spawn_idle_reaper(&self) {
        let weak = Arc::downgrade(&self.sampler);
        std::thread::spawn(move || loop {
            let Some(shared) = weak.upgrade() else { return };
            let Some(wait) = drop_if_idle(&shared, IDLE_DROP_AFTER) else { return };
            drop(shared);
            std::thread::sleep(wait);
        });
    }

    /// 폴더 크기가 오래됐으면 별도 스레드에서 다시 잰다 (응답은 기다리지 않는다)
    fn refresh_dir_sizes_if_stale(&self, roots: &[InstanceRoot]) {
        let mut state = self.dir_sizes.lock().unwrap_or_else(|e| e.into_inner());
        let stale = state.measured_at.is_none_or(|(t, _)| t.elapsed() > DIR_SIZE_TTL);
        if state.running || !stale {
            return;
        }
        state.running = true;
        drop(state);
        let jobs: Vec<(String, Vec<PathBuf>)> =
            roots.iter().map(|r| (r.id.clone(), outermost(&r.dirs))).collect();
        let shared = self.dir_sizes.clone();
        std::thread::spawn(move || {
            let sizes = measure_dirs_once(jobs, crate::utils::dir_size);
            let mut state = shared.lock().unwrap_or_else(|e| e.into_inner());
            state.sizes = sizes;
            state.measured_at = Some((Instant::now(), crate::utils::now_ms()));
            state.running = false;
        });
    }
}

fn build_snapshot(
    sampler: &Sampler,
    roots: &[InstanceRoot],
    extra_dirs: &[PathBuf],
    sizes: &DirSizes,
    window: Duration,
    net: net_trace::Taken,
) -> MetricsSnapshot {
    let sys = &sampler.system;
    let cores = sys.cpus().len().max(1);
    // 리눅스 스레드(태스크)는 프로세스의 메모리·CPU를 나눠 쓴다: 더하면 스레드 수만큼 부푼다
    let procs: HashMap<u32, ProcSample> = sys
        .processes()
        .iter()
        .filter(|(_, p)| p.thread_kind().is_none())
        .map(|(pid, p)| {
            // 이번에 IO 카운터를 안 읽었으면 sysinfo는 지난번 차이를 그대로 준다
            let io = p.disk_usage();
            let (read, written) = if sampler.proc_io { (io.read_bytes, io.written_bytes) } else { (0, 0) };
            (
                pid.as_u32(),
                ProcSample {
                    parent: p.parent().map(Pid::as_u32),
                    cpu: p.cpu_usage(),
                    memory: p.memory(),
                    read,
                    written,
                },
            )
        })
        .collect();
    let pids: Vec<_> = roots.iter().filter_map(|r| r.pid.map(|p| (r.id.as_str(), p))).collect();
    let (by_instance, others, owners) = attribute(&procs, &pids);
    let (net_trace, net_by_instance) = match net {
        Ok((counts, net_window)) => {
            let ports: Vec<(String, Vec<crate::port_check::PublicPort>)> =
                roots.iter().map(|r| (r.id.clone(), r.ports.clone())).collect();
            let s = net_trace::split(&counts, &owners, &ports);
            let rate = |b: u64| per_sec(b, net_window);
            let (inst_rx, inst_tx) = s.by_instance.values().fold((0, 0), |a, b| (a.0 + b.0, a.1 + b.1));
            let metrics = NetTraceMetrics {
                status: "on",
                window_ms: net_window.as_millis() as u64,
                rx_bps: rate(inst_rx + s.others.0),
                tx_bps: rate(inst_tx + s.others.1),
                others_rx_bps: rate(s.others.0),
                others_tx_bps: rate(s.others.1),
                ports: s
                    .ports
                    .into_iter()
                    .map(|p| PortTraffic {
                        instance_id: p.instance_id,
                        field: p.field,
                        port: p.port,
                        protocol: p.protocol,
                        rx_bps: rate(p.rx),
                        tx_bps: rate(p.tx),
                    })
                    .collect(),
            };
            let by: HashMap<String, (u64, u64)> =
                s.by_instance.into_iter().map(|(id, (rx, tx))| (id, (rate(rx), rate(tx)))).collect();
            (metrics, Some(by))
        }
        Err(status) => (NetTraceMetrics::status(status), None),
    };

    let instances: Vec<InstanceMetrics> = roots
        .iter()
        .map(|r| {
            let u = by_instance.get(r.id.as_str()).cloned().unwrap_or_default();
            InstanceMetrics {
                id: r.id.clone(),
                name: r.name.clone(),
                running: u.processes > 0,
                process_count: u.processes,
                cpu_percent: u.cpu / cores as f32,
                memory_bytes: u.memory,
                disk_read_bps: per_sec(u.read, window),
                disk_write_bps: per_sec(u.written, window),
                net_rx_bps: net_by_instance.as_ref().map(|m| m.get(&r.id).map_or(0, |v| v.0)),
                net_tx_bps: net_by_instance.as_ref().map(|m| m.get(&r.id).map_or(0, |v| v.1)),
            }
        })
        .collect();

    let inst_cpu: f32 = instances.iter().map(|i| i.cpu_percent).sum();
    // 프로세스 합과 전체 값은 재는 시점이 조금 달라 어긋난다: 전체가 인스턴스 합보다 작아지지 않게 맞춘다
    let total_cpu = sys.global_cpu_usage().clamp(0.0, 100.0).max(inst_cpu.min(100.0));
    let inst_mem: u64 = instances.iter().map(|i| i.memory_bytes).sum();
    let total_mem = sys.total_memory();
    let used_mem = total_mem.saturating_sub(sys.available_memory()).max(inst_mem.min(total_mem));

    let disk_io = match sampler.physical_rates {
        Some((_, (read, write))) => DiskIoMetrics { read_bps: read, write_bps: write, source: "physical", per_instance: false },
        // 물리 카운터가 없는 OS: 프로세스 IO 합 (캐시 포함이라 실제보다 크다)
        None => DiskIoMetrics {
            read_bps: per_sec(others.read, window) + instances.iter().map(|i| i.disk_read_bps).sum::<u64>(),
            write_bps: per_sec(others.written, window) + instances.iter().map(|i| i.disk_write_bps).sum::<u64>(),
            source: "process",
            per_instance: false,
        },
    };

    let (mut rx, mut tx) = (0u64, 0u64);
    let mut adapters: Vec<AdapterMetrics> = Vec::new();
    for (name, data) in sampler.networks.iter() {
        let name = name.to_string_lossy();
        if is_loopback(&name) {
            continue;
        }
        rx += data.received();
        tx += data.transmitted();
        adapters.push(AdapterMetrics {
            name: name.into_owned(),
            rx_bps: per_sec(data.received(), window),
            tx_bps: per_sec(data.transmitted(), window),
        });
    }
    adapters.sort_by(|a, b| a.name.cmp(&b.name));
    let hw = &sampler.hw;

    MetricsSnapshot {
        sampled_at_ms: crate::utils::now_ms(),
        window_ms: window.as_millis() as u64,
        cpu: CpuMetrics {
            cores,
            total_percent: total_cpu,
            others_percent: (total_cpu - inst_cpu).max(0.0),
            clock_mhz: hw.cpu_clock_mhz,
            temp_c: hw.cpu_temp_c,
        },
        memory: MemoryMetrics {
            total_bytes: total_mem,
            used_bytes: used_mem,
            others_bytes: used_mem.saturating_sub(inst_mem),
            clock_mhz: hw.memory_clock_mhz,
        },
        disk_io,
        network: NetworkMetrics { rx_bps: per_sec(rx, window), tx_bps: per_sec(tx, window), per_instance: false },
        disks: build_disks(&sampler.disks, roots, extra_dirs, sizes),
        instances,
        net_trace,
        volumes: build_volumes(&sampler.disks, &hw.disk_rpm),
        adapters,
        gpus: hw.gpus.as_ref().map(|gpus| {
            gpus.iter()
                .map(|g| GpuMetrics { name: g.name.clone(), util_percent: g.util_percent, clock_mhz: g.clock_mhz, temp_c: g.temp_c })
                .collect()
        }),
    }
}

fn is_loopback(name: &str) -> bool {
    let lname = name.to_lowercase();
    lname == "lo" || lname.contains("loopback")
}

/// 드라이브 문자로 시작하는 마운트(`C:\`)의 문자
fn drive_letter(mount: &str) -> Option<char> {
    let mut chars = mount.chars();
    let c = chars.next().filter(char::is_ascii_alphabetic)?;
    (chars.next() == Some(':')).then(|| c.to_ascii_uppercase())
}

/// "ssd" | "hdd" | "unknown"
pub(crate) fn disk_kind(d: &sysinfo::Disk) -> &'static str {
    match d.kind() {
        sysinfo::DiskKind::SSD => "ssd",
        sysinfo::DiskKind::HDD => "hdd",
        sysinfo::DiskKind::Unknown(_) => "unknown",
    }
}

/// 모든 디스크 (마운트 하나에 하나, 이름순). 크기가 0인 가상 파일 시스템은 뺀다
fn build_volumes(disks: &Disks, rpm: &HashMap<char, u32>) -> Vec<VolumeMetrics> {
    let mut out: Vec<VolumeMetrics> = disks
        .iter()
        .filter(|d| d.total_space() > 0)
        .map(|d| {
            let mount = d.mount_point().to_string_lossy().to_string();
            let kind = disk_kind(d);
            let rpm = drive_letter(&mount).and_then(|c| rpm.get(&c).copied());
            VolumeMetrics {
                name: d.name().to_string_lossy().to_string(),
                kind,
                total_bytes: d.total_space(),
                available_bytes: d.available_space(),
                rpm,
                mount,
            }
        })
        .collect();
    out.sort_by(|a, b| a.mount.cmp(&b.mount));
    out.dedup_by(|a, b| a.mount == b.mount);
    out
}

/// 데이터 폴더나 인스턴스 폴더가 있는 디스크만 보여 준다
fn build_disks(disks: &Disks, roots: &[InstanceRoot], extra_dirs: &[PathBuf], sizes: &DirSizes) -> Vec<DiskMetrics> {
    let mut mounts: Vec<(String, u64, u64)> = disks
        .iter()
        .map(|d| (d.mount_point().to_string_lossy().to_string(), d.total_space(), d.available_space()))
        .filter(|(_, total, _)| *total > 0)
        .collect();
    mounts.sort_by(|a, b| a.0.cmp(&b.0));
    mounts.dedup_by(|a, b| a.0 == b.0);
    let names: Vec<String> = mounts.iter().map(|m| m.0.clone()).collect();

    let mut wanted: Vec<&str> = Vec::new();
    let all_dirs = roots.iter().flat_map(|r| r.dirs.iter()).chain(extra_dirs.iter());
    for dir in all_dirs {
        if let Some(m) = mount_for(dir, &names) {
            if !wanted.contains(&m) {
                wanted.push(m);
            }
        }
    }

    let mut out: Vec<DiskMetrics> = mounts
        .iter()
        .filter(|(m, _, _)| wanted.contains(&m.as_str()))
        .map(|(mount, total, avail)| {
            let mut shares: Vec<DiskShare> = Vec::new();
            for r in roots {
                let bytes: u64 = sizes
                    .sizes
                    .get(&r.id)
                    .map(|dirs| {
                        dirs.iter().filter(|(d, _)| mount_for(d, &names) == Some(mount.as_str())).map(|(_, b)| *b).sum()
                    })
                    .unwrap_or(0);
                if bytes > 0 {
                    shares.push(DiskShare { id: r.id.clone(), bytes });
                }
            }
            let used = total.saturating_sub(*avail);
            let inst: u64 = shares.iter().map(|s| s.bytes).sum();
            DiskMetrics {
                mount: mount.clone(),
                total_bytes: *total,
                available_bytes: *avail,
                others_bytes: used.saturating_sub(inst),
                instances: shares,
                sizes_at_ms: sizes.measured_at.map(|(_, ms)| ms),
            }
        })
        .collect();
    // 데이터 폴더가 있는 디스크가 먼저 (extra_dirs의 첫 항목이 데이터 폴더)
    let primary = extra_dirs.first().and_then(|d| mount_for(d, &names)).map(String::from);
    out.sort_by_key(|d| Some(&d.mount) != primary.as_ref());
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cached_summary_omits_instance_disk_rates_with_physical_counters() {
        let monitor = SystemMonitor::new();
        let roots = vec![InstanceRoot {
            id: "sample".into(), name: "sample".into(), pid: Some(123), dirs: vec![], ports: vec![],
        }];
        // 사용자 PC의 프로세스와 디스크를 조회하지 않고, 펼친 표본을 메모리에 넣는다.
        let mut sampler = Sampler {
            system: System::new().unwrap(), networks: Networks::new().unwrap(), disks: Disks::new().unwrap(),
            disks_listed_at: None, last_refresh: None, last: None, physical_io: PhysicalIo::new(),
            physical_rates: Some((Instant::now(), (500, 600))), proc_io: true, last_request: Instant::now(),
            hardware: Hardware::new(), hw: hardware::Reading::default(),
        };
        let mut snapshot = build_snapshot(&sampler, &roots, &[], &DirSizes::default(), Duration::from_secs(1), Err("off"));
        let row = &mut snapshot.instances[0];
        row.running = true;
        row.process_count = 1;
        row.disk_read_bps = 100;
        row.disk_write_bps = 200;
        let sampled = snapshot.sampled_at_ms;
        sampler.last = Some(CachedSample { at: Instant::now(), roots: roots.clone(), extra_dirs: vec![], snapshot });
        *monitor.sampler.lock().unwrap() = Some(sampler);
        let summary = monitor.sample(&roots, &[], false, false);
        assert_eq!(summary.sampled_at_ms, sampled);
        assert_eq!((summary.disk_io.source, summary.disk_io.read_bps, summary.disk_io.write_bps), ("physical", 500, 600));
        let row = &summary.instances[0];
        assert_eq!((row.disk_read_bps, row.disk_write_bps), (0, 0), "summary must omit per-process rates");
        let full = monitor.sample(&roots, &[], true, false);
        let cached = &full.instances[0];
        assert_eq!((cached.disk_read_bps, cached.disk_write_bps), (100, 200));
    }

    fn p(parent: Option<u32>, cpu: f32, memory: u64, read: u64) -> ProcSample {
        ProcSample { parent, cpu, memory, read, written: 0 }
    }

    #[test]
    fn host_memory_is_the_physical_total_in_bytes() {
        // 모듈이 힙 기본값을 PC에 맞춰 정할 때 쓰는 값: 0이 아니고, 테스트 머신이 가진 최소 크기(64MB)보다 크다
        let total = host_memory_bytes().expect("total memory");
        assert!(total > 64 * 1024 * 1024, "{total}");
        assert_eq!(host_memory_bytes(), Some(total), "한 번 잰 값을 다시 쓴다");
    }

    #[test]
    fn instance_share_covers_its_whole_process_tree_and_nothing_else() {
        // 1(init) ─ 10(runner) ─ 11(java) ─ 12(child)
        //         └ 20(other game, instance b)
        //         └ 30(browser)
        let procs: HashMap<u32, ProcSample> = [
            (1, p(None, 1.0, 10, 0)),
            (10, p(Some(1), 0.5, 5, 0)),
            (11, p(Some(10), 150.0, 2000, 300)),
            (12, p(Some(11), 10.0, 100, 50)),
            (20, p(Some(1), 40.0, 800, 0)),
            (30, p(Some(1), 20.0, 1500, 7)),
        ]
        .into();
        let roots = [("a", 11), ("b", 20), ("gone", 99)];
        let (by, others, owners) = attribute(&procs, &roots);

        assert_eq!(by["a"], Usage { processes: 2, cpu: 160.0, memory: 2100, read: 350, written: 0 });
        assert_eq!(by["b"].processes, 1);
        assert_eq!(by["gone"], Usage::default());
        // 러너(10)와 init은 인스턴스 몫이 아니다
        assert_eq!(others, Usage { processes: 3, cpu: 21.5, memory: 1515, read: 7, written: 0 });
        // 네트워크 몫을 나눌 PID 주인: 인스턴스 트리만
        assert_eq!(owners[&12], Some("a"));
        assert_eq!(owners[&20], Some("b"));
        assert_eq!((owners[&10], owners[&30]), (None, None));
    }

    #[test]
    fn no_active_servers_leave_all_io_to_other_processes() {
        let procs = [(1, p(None, 1.0, 10, 7)), (2, p(Some(1), 2.0, 20, 8))].into();
        let (by, others, owners) = attribute(&procs, &[]);
        assert!(by.is_empty() && owners.is_empty());
        assert_eq!(others, Usage { processes: 2, cpu: 3.0, memory: 30, read: 15, written: 0 });
    }

    #[test]
    fn parent_cycles_do_not_hang() {
        let procs: HashMap<u32, ProcSample> =
            [(5, p(Some(6), 1.0, 1, 0)), (6, p(Some(5), 1.0, 1, 0)), (9, p(None, 1.0, 1, 0))].into();
        let (_, others, _) = attribute(&procs, &[("running", 9)]);
        assert_eq!(others.processes, 2);
    }

    #[test]
    fn paths_map_to_their_longest_mount() {
        let mounts = vec!["/".to_string(), "/data".to_string(), r"C:\".to_string(), r"D:\".to_string()];
        assert_eq!(mount_for(Path::new("/data/saba/instances/a"), &mounts), Some("/data"));
        assert_eq!(mount_for(Path::new("/database"), &mounts), Some("/"));
        assert_eq!(mount_for(Path::new(r"d:\Games\srv"), &mounts), Some(r"D:\"));
        assert_eq!(mount_for(Path::new(r"E:\x"), &[r"C:\".to_string()]), None);
    }

    #[test]
    fn only_drive_mounts_have_a_letter() {
        assert_eq!(drive_letter(r"c:\"), Some('C'));
        assert_eq!(drive_letter(r"D:\Games"), Some('D'));
        assert_eq!(drive_letter("/mnt/c"), None);
        assert_eq!(drive_letter("C"), None);
    }

    #[test]
    fn nested_instance_dirs_are_counted_once() {
        let dirs = vec![PathBuf::from("/s/a/world"), PathBuf::from("/s/a"), PathBuf::from("/t")];
        assert_eq!(outermost(&dirs), vec![PathBuf::from("/s/a"), PathBuf::from("/t")]);
    }

    #[test]
    fn a_folder_shared_by_instances_is_measured_once_but_shown_for_each() {
        let shared = PathBuf::from("/srv/shared");
        let jobs = vec![
            ("a".to_string(), vec![shared.clone(), PathBuf::from("/srv/a")]),
            ("b".to_string(), vec![shared.clone()]),
            ("c".to_string(), vec![shared.clone()]),
        ];
        let mut walked = Vec::new();
        let sizes = measure_dirs_once(jobs, |d| {
            walked.push(d.to_path_buf());
            d.as_os_str().len() as u64
        });
        assert_eq!(walked, vec![shared.clone(), PathBuf::from("/srv/a")]);
        for id in ["a", "b", "c"] {
            assert!(sizes[id].contains(&(shared.clone(), 11)), "{id}: {:?}", sizes[id]);
        }
        assert_eq!(sizes["a"].len(), 2);
    }

    #[test]
    #[cfg(not(windows))]
    fn stopping_net_trace_drops_the_session_and_the_cached_sample() {
        net_trace::fake_start(true);
        let monitor = SystemMonitor::new();
        monitor.set_net_trace(true);
        assert_eq!(monitor.sample(&[], &[], true, false).net_trace.status, "starting");
        std::thread::sleep(MIN_SAMPLE_INTERVAL);
        assert_eq!(monitor.sample(&[], &[], true, false).net_trace.status, "on");
        // 권한을 거두면 세던 세션과 직전 표본을 버린다: 다음 요청은 새로 연다
        monitor.stop_net_trace();
        assert_eq!(monitor.sample(&[], &[], true, false).net_trace.status, "starting");
        net_trace::fake_start(false);
    }

    #[test]
    fn turning_net_trace_on_does_not_reuse_the_off_sample() {
        let monitor = SystemMonitor::new();
        assert_eq!(monitor.sample(&[], &[], true, false).net_trace.status, "off");
        monitor.set_net_trace(true);
        // 직전 표본은 900ms 동안 재사용하지만, 옵션이 바뀌면 새로 뜬다
        assert_ne!(monitor.sample(&[], &[], true, false).net_trace.status, "off");
    }

    #[test]
    fn sample_reports_live_machine_totals() {
        let monitor = SystemMonitor::new();
        let me = std::process::id();
        let roots = vec![InstanceRoot { id: "me".into(), name: "test".into(), pid: Some(me), dirs: vec![], ports: vec![] }];
        let snap = monitor.sample(&roots, &[], false, false);
        assert!(snap.memory.total_bytes > 0);
        assert!(snap.memory.used_bytes >= snap.memory.others_bytes);
        assert!(snap.cpu.total_percent <= 100.0 && snap.cpu.total_percent >= snap.cpu.others_percent);
        assert!(snap.window_ms > 0);
        // 리눅스는 /proc/diskstats로 실제 디스크를 잰다
        #[cfg(target_os = "linux")]
        assert_eq!(snap.disk_io.source, "physical");
        let inst = &snap.instances[0];
        assert!(inst.running && inst.memory_bytes > 0);
        // 고를 수 있는 디스크·어댑터 목록 (루프백은 빠진다)
        assert!(!snap.volumes.is_empty() && snap.volumes.iter().all(|v| v.total_bytes > 0));
        assert!(snap.adapters.iter().all(|a| !is_loopback(&a.name)));
        // 바로 다시 부르면 같은 표본
        assert_eq!(monitor.sample(&roots, &[], false, false).sampled_at_ms, snap.sampled_at_ms);
        // 요약 요청은 폴더 크기를 재지 않는다
        assert!(monitor.dir_sizes.lock().unwrap().measured_at.is_none() && !monitor.dir_sizes.lock().unwrap().running);
        // 옵션이 꺼져 있으면 서버별 네트워크를 세지 않는다
        assert_eq!(snap.net_trace.status, "off");
        assert_eq!(inst.net_rx_bps, None);
    }

    #[test]
    fn a_server_stop_is_visible_within_the_sample_interval() {
        let monitor = SystemMonitor::new();
        let mut roots = [InstanceRoot {
            id: "sample".into(),
            name: "sample".into(),
            pid: Some(std::process::id()),
            dirs: vec![],
            ports: vec![],
        }];
        let running = monitor.sample(&roots, &[], false, false);
        assert!(running.instances[0].running);

        roots[0].pid = None;
        let stopped = monitor.sample(&roots, &[], false, false);
        let server = &stopped.instances[0];
        assert!(!server.running);
        assert_eq!((server.process_count, server.memory_bytes), (0, 0));
        assert_eq!(monitor.sample(&roots, &[], false, false).sampled_at_ms, stopped.sampled_at_ms);
    }

    #[test]
    fn cached_summary_shows_a_finished_directory_measurement_without_another_sample() {
        let monitor = SystemMonitor::new();
        let relay = monitor.sample(&[], &[], false, false);
        let dirs = [PathBuf::from(&relay.volumes[0].mount)];
        let summary = monitor.sample(&[], &dirs, false, false);
        assert_eq!(summary.sampled_at_ms, relay.sampled_at_ms);
        assert!(summary.disks[0].sizes_at_ms.is_none());
        monitor.dir_sizes.lock().unwrap().measured_at = Some((Instant::now(), 1234));
        let full = monitor.sample(&[], &dirs, true, false);
        assert_eq!(full.disks[0].sizes_at_ms, Some(1234));
        assert_eq!(full.sampled_at_ms, summary.sampled_at_ms);
        let relay = monitor.sample(&[], &[], false, false);
        assert!(relay.disks.is_empty());
        assert_eq!(relay.sampled_at_ms, full.sampled_at_ms);
    }

    #[test]
    fn gpu_is_read_only_when_asked() {
        let monitor = SystemMonitor::new();
        // GPU를 고르지 않은 화면은 NVIDIA 라이브러리를 올리지 않는다 (한 번 올리면 약 20MB가 데몬이 끝날 때까지 남는다)
        assert!(monitor.sample(&[], &[], false, false).gpus.is_none());
        // 직전 표본이 GPU 없이 떴으면 GPU를 원하는 요청은 그 표본을 재사용하지 않는다
        let with_gpu = monitor.sample(&[], &[], false, true);
        assert!(with_gpu.gpus.is_some());
        let summary = monitor.sample(&[], &[], false, false);
        assert!(summary.gpus.is_none());
        assert_eq!(summary.sampled_at_ms, with_gpu.sampled_at_ms);
    }

    #[test]
    fn missed_physical_reading_reuses_the_last_one_until_stale() {
        let t0 = Instant::now();
        let prev = carry_physical(None, Some((10, 20)), t0);
        assert_eq!(prev, Some((t0, (10, 20))));
        assert_eq!(carry_physical(prev, None, t0 + Duration::from_secs(2)), prev);
        assert_eq!(carry_physical(prev, None, t0 + STALE_AFTER + Duration::from_secs(1)), None);
        let t1 = t0 + Duration::from_secs(3);
        assert_eq!(carry_physical(prev, Some((1, 2)), t1), Some((t1, (1, 2))));
    }

    #[test]
    fn idle_sampler_is_dropped_and_rebuilt_on_next_request() {
        let monitor = SystemMonitor::new();
        monitor.sample(&[], &[], false, false);
        assert!(drop_if_idle(&monitor.sampler, Duration::from_secs(3600)).is_some());
        assert!(monitor.sampler.lock().unwrap().is_some());
        assert!(drop_if_idle(&monitor.sampler, Duration::ZERO).is_none());
        assert!(monitor.sampler.lock().unwrap().is_none());
        assert!(monitor.sample(&[], &[], false, false).memory.total_bytes > 0);
        assert!(monitor.sampler.lock().unwrap().is_some());
    }

    /// 리눅스는 스레드도 /proc 항목이라 sysinfo가 프로세스처럼 준다. 스레드는 프로세스와 메모리를 같이 쓰므로
    /// 더하면 스레드 수만큼 부풀어 100%를 넘는다: 서버 몫에는 프로세스만 센다
    #[cfg(target_os = "linux")]
    #[test]
    fn threads_are_not_counted_as_processes() {
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let threads: Vec<_> = (0..16)
            .map(|_| {
                let stop = stop.clone();
                std::thread::spawn(move || {
                    while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                        std::thread::sleep(Duration::from_millis(20));
                    }
                })
            })
            .collect();
        let monitor = SystemMonitor::new();
        let roots = vec![InstanceRoot { id: "me".into(), name: "test".into(), pid: Some(std::process::id()), dirs: vec![], ports: vec![] }];
        let me = monitor.sample(&roots, &[], false, false).instances.remove(0);
        stop.store(true, std::sync::atomic::Ordering::Relaxed);
        threads.into_iter().for_each(|t| t.join().unwrap());
        let status = std::fs::read_to_string("/proc/self/status").unwrap();
        let rss_kb: u64 = status.lines().find_map(|l| l.strip_prefix("VmRSS:")).and_then(|v| v.split_whitespace().next()?.parse().ok()).unwrap();
        assert!(me.process_count < 16, "threads counted as processes: {}", me.process_count);
        assert!(me.memory_bytes < rss_kb * 1024 * 4, "memory summed per thread: {} vs RSS {} kB", me.memory_bytes, rss_kb);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn summary_skips_process_io_and_full_view_measures_a_fresh_window() {
        let monitor = SystemMonitor::new();
        let roots = vec![InstanceRoot { id: "me".into(), name: "test".into(), pid: Some(std::process::id()), dirs: vec![], ports: vec![] }];
        // 첫 표본은 물리 카운터를 아직 못 읽어 프로세스 IO도 읽는다
        monitor.sample(&roots, &[], false, false);
        std::thread::sleep(MIN_SAMPLE_INTERVAL);
        let summary = monitor.sample(&roots, &[], false, false);
        assert!(!monitor.sampler.lock().unwrap().as_ref().unwrap().proc_io);
        assert_eq!(summary.instances[0].disk_read_bps + summary.instances[0].disk_write_bps, 0);
        // 펼친 화면은 직전 요약 표본을 재사용하지 않고 프로세스 IO를 짧은 구간으로 새로 잰다
        let full = monitor.sample(&roots, &[], true, false);
        assert!(monitor.sampler.lock().unwrap().as_ref().unwrap().proc_io);
        assert_ne!(full.sampled_at_ms, summary.sampled_at_ms);
        assert!(full.window_ms >= 250);
    }
}
