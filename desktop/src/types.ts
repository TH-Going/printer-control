export type PrinterActivity =
  | 'idle'
  | 'sleep'
  | 'ready_warning'
  | 'printing'
  | 'scanning'
  | 'copying'
  | 'canceling'
  | 'warming'
  | 'error'
  | 'offline'
  | 'unknown';

export interface AppConfig {
  relay_host: string;
  relay_port: number;
  token: string;
  local_print_port: number;
  local_http_port: number;
  local_ipp_port?: number;
  printer_name: string;
  poll_interval_secs: number;
  minimize_to_tray: boolean;
  auto_pause_when_busy: boolean;
  github_proxy: string;
}

export interface UpdateCheckResult {
  has_update: boolean;
  current_version: string;
  latest_version: string;
  release_name: string;
  release_notes: string;
  published_at: string;
  html_url: string;
  asset_name: string | null;
  asset_size: number | null;
  download_url: string | null;
  repo_url: string;
}

export interface UpdateDownloadProgress {
  downloaded: number;
  total: number;
  percent: number;
  stage: 'connecting' | 'downloading' | 'installing' | 'launching' | string;
}

export interface RelayTelemetry {
  printer_ip: string;
  print_port: number;
  http_port: number;
  bind_source_ip: string | null;
  active_print_sessions: number;
  active_print_bytes: number;
  total_print_sessions: number;
  uptime_secs: number;
  has_windows_driver?: boolean;
}

export interface PrinterDeviceInfo {
  model_name: string | null;
  serial_number: string | null;
  toner_percent: number | null;
  drum_percent: number | null;
  total_pages: number | null;
  print_pages: number | null;
  copy_pages: number | null;
  scan_pages: number | null;
  jam_count: number | null;
}

export interface PrinterLiveSnapshot {
  relay_connected: boolean;
  relay_latency_ms: number | null;
  relay_error: string | null;
  relay_telemetry: RelayTelemetry | null;
  activity: PrinterActivity;
  severity: 'ok' | 'warning' | 'busy' | 'error' | 'offline';
  display_text: string;
  raw_status_text: string | null;
  raw_status_class: string | null;
  device_info: PrinterDeviceInfo;
  checked_at: string;
}

export interface WindowsPrinterInfo {
  name: string;
  port_name: string;
  driver_name: string;
  is_paused: boolean;
  is_relay_port: boolean;
  job_count: number;
  status_text: string;
}

export interface WindowsPrintJob {
  job_id: number;
  document_name: string;
  user_name: string;
  status_flags: number;
  status_label: string;
  is_paused: boolean;
  is_printing: boolean;
  is_error: boolean;
  total_pages: number;
  pages_printed: number;
  size_bytes: number;
  position: number;
  submitted_at: string;
}

export interface QueueSnapshot {
  printer_name: string;
  printer_found: boolean;
  printer_paused: boolean;
  jobs: WindowsPrintJob[];
  error: string | null;
}

export interface ActiveTransferInfo {
  active: boolean;
  document_name: string;
  bytes_sent: number;
  rate_bps: number;
  elapsed_ms: number;
}

export interface ListenerStatus {
  print_listening: boolean;
  print_port: number;
  print_error: string | null;
  http_listening: boolean;
  http_port: number;
  http_error: string | null;
}

export interface LocalHistoryItem {
  id: string;
  document_name: string;
  printer_name: string;
  bytes_sent: number;
  duration_ms: number;
  status: 'completed' | 'aborted' | 'failed';
  error_message: string | null;
  finished_at: string;
}

export interface DashboardPayload {
  config: AppConfig;
  live: PrinterLiveSnapshot;
  queue: QueueSnapshot;
  transfer: ActiveTransferInfo;
  listeners: ListenerStatus;
  history: LocalHistoryItem[];
  notify_when_idle: boolean;
  auto_paused_by_app: boolean;
  config_file_path: string;
}

export interface LinkDiagnostics {
  local_print_listening: boolean;
  local_print_port: number;
  local_http_listening: boolean;
  local_http_port: number;
  relay_ok: boolean;
  relay_latency_ms: number | null;
  relay_message: string;
  printer_print_ok: boolean;
  printer_print_message: string;
  printer_http_ok: boolean;
  printer_http_message: string;
}
