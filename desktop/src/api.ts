import { invoke } from '@tauri-apps/api/core';
import type {
  AppConfig,
  DashboardPayload,
  LinkDiagnostics,
  PrinterLiveSnapshot,
  UpdateCheckResult,
  WindowsPrinterInfo,
} from './types';

export const desktopApi = {
  getDashboard: () => invoke<DashboardPayload>('get_dashboard'),
  refreshLiveStatus: (fullInfo = false) =>
    invoke<PrinterLiveSnapshot>('refresh_live_status', { fullInfo }),
  saveConfig: (newConfig: AppConfig) =>
    invoke<AppConfig>('save_app_config', { newConfig }),
  setNotifyWhenIdle: (enabled: boolean) =>
    invoke<boolean>('set_notify_when_idle', { enabled }),
  listWindowsPrinters: () => invoke<WindowsPrinterInfo[]>('list_windows_printers'),
  listWindowsDrivers: () => invoke<string[]>('list_windows_drivers'),
  controlPrintJob: (jobId: number, action: 'pause' | 'resume' | 'cancel' | 'delete') =>
    invoke<void>('control_print_job', { jobId, action }),
  controlPrinterQueue: (action: 'pause' | 'resume' | 'purge') =>
    invoke<void>('control_printer_queue', { action }),
  abortActiveTransfer: () => invoke<boolean>('abort_active_transfer'),
  runDiagnostics: () => invoke<LinkDiagnostics>('run_diagnostics'),
  oneClickSetupPrinter: (printerName?: string) =>
    invoke<string>('one_click_setup_printer', { printerName: printerName || null }),
  setupRelayPort: (printerName?: string, driverName?: string) =>
    invoke<string>('setup_relay_port', {
      printerName: printerName || null,
      driverName: driverName || null,
    }),
  openPrinterWebPage: () => invoke<void>('open_printer_web_page'),
  openSystemQueue: () => invoke<void>('open_system_queue'),
  openAddPrinterWizard: () => invoke<void>('open_add_printer_wizard'),
  openExternalUrl: (url: string) => invoke<void>('open_external_url', { url }),
  getAppVersion: () => invoke<string>('get_app_version'),
  checkForUpdate: () => invoke<UpdateCheckResult>('check_for_update'),
  installGithubUpdate: (downloadUrl: string, assetName: string) =>
    invoke<string>('install_github_update', { downloadUrl, assetName }),
  clearLocalHistory: () => invoke<void>('clear_local_history'),
};
