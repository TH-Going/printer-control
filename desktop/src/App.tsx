import React, { useCallback, useEffect, useState } from 'react';
import { listen } from '@tauri-apps/api/event';
import {
  BellFilled,
  BellOutlined,
  ClearOutlined,
  CloudDownloadOutlined,
  DeleteOutlined,
  ExportOutlined,
  GlobalOutlined,
  PauseCircleOutlined,
  PlayCircleOutlined,
  PrinterOutlined,
  RadarChartOutlined,
  ReloadOutlined,
  SettingOutlined,
  StopOutlined,
  SyncOutlined,
  ThunderboltOutlined,
  UnorderedListOutlined,
} from '@ant-design/icons';
import {
  Alert,
  Badge,
  Button,
  Col,
  Collapse,
  Drawer,
  Flex,
  Form,
  Input,
  InputNumber,
  message,
  Popconfirm,
  Progress,
  Row,
  Segmented,
  Select,
  Space,
  Switch,
  Tag,
  Tooltip,
  Typography,
} from 'antd';
import { desktopApi } from './api';
import type {
  AppConfig,
  DashboardPayload,
  LinkDiagnostics,
  PrinterActivity,
  UpdateCheckResult,
  UpdateDownloadProgress,
  WindowsPrinterInfo,
} from './types';

const GITHUB_RELEASES_URL = 'https://github.com/TH-Going/printer-control/releases';

function formatBytes(bytes: number): string {
  if (!bytes || bytes <= 0) return '0 B';
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`;
  return `${(bytes / (1024 * 1024)).toFixed(2)} MB`;
}

function formatDuration(ms: number): string {
  if (ms < 1000) return `${ms} ms`;
  return `${(ms / 1000).toFixed(1)} s`;
}

function dotClassForActivity(activity: PrinterActivity, severity: string): string {
  if (activity === 'scanning' || activity === 'copying' || activity === 'canceling') {
    return 'scan';
  }
  if (activity === 'printing' || activity === 'warming') {
    return 'busy';
  }
  return severity;
}

function compactStatusLabel(
  activity: PrinterActivity,
  rawText: string | null,
  connected: boolean,
): { text: string; color: string } {
  if (!connected) return { text: '未连接', color: 'error' };
  switch (activity) {
    case 'idle':
      return { text: '空闲', color: 'success' };
    case 'sleep':
      return { text: '休眠就绪', color: 'success' };
    case 'ready_warning':
      return { text: rawText ? `可打 · ${rawText}` : '维护提醒', color: 'gold' };
    case 'printing':
      return { text: '正在打印', color: 'processing' };
    case 'warming':
      return { text: '预热中', color: 'processing' };
    case 'scanning':
      return { text: '正在扫描', color: 'orange' };
    case 'copying':
      return { text: '正在复印', color: 'orange' };
    case 'canceling':
      return { text: '正在取消', color: 'orange' };
    case 'error':
      return { text: rawText || '异常', color: 'error' };
    case 'offline':
      return { text: '离线', color: 'error' };
    default:
      return { text: rawText || '在线', color: 'default' };
  }
}

export const App: React.FC = () => {
  const [data, setData] = useState<DashboardPayload | null>(null);
  const [view, setView] = useState<'queue' | 'history'>('queue');
  const [drawerOpen, setDrawerOpen] = useState(false);
  const [refreshing, setRefreshing] = useState(false);
  const [printers, setPrinters] = useState<WindowsPrinterInfo[]>([]);
  const [diag, setDiag] = useState<LinkDiagnostics | null>(null);
  const [diagLoading, setDiagLoading] = useState(false);
  const [savingCfg, setSavingCfg] = useState(false);
  const [installingPrinter, setInstallingPrinter] = useState(false);
  const [formInitialized, setFormInitialized] = useState(false);
  const [appVersion, setAppVersion] = useState<string>('0.1.0');
  const [updateInfo, setUpdateInfo] = useState<UpdateCheckResult | null>(null);
  const [checkingUpdate, setCheckingUpdate] = useState(false);
  const [updateError, setUpdateError] = useState<string | null>(null);
  const [downloadingUpdate, setDownloadingUpdate] = useState(false);
  const [downloadProgress, setDownloadProgress] = useState<UpdateDownloadProgress | null>(null);

  const [form] = Form.useForm<AppConfig>();

  const loadDashboard = useCallback(async () => {
    try {
      const payload = await desktopApi.getDashboard();
      setData(payload);
      if (!formInitialized) {
        form.setFieldsValue(payload.config);
        setFormInitialized(true);
      }
    } catch (err) {
      console.error('getDashboard failed:', err);
    }
  }, [form, formInitialized]);

  const loadPrinters = useCallback(async () => {
    try {
      setPrinters(await desktopApi.listWindowsPrinters());
    } catch {
      // ignore
    }
  }, []);

  useEffect(() => {
    void loadDashboard();
    void loadPrinters();
    const timer = window.setInterval(() => void loadDashboard(), 1800);
    return () => window.clearInterval(timer);
  }, [loadDashboard, loadPrinters]);

  useEffect(() => {
    let active = true;
    void desktopApi
      .getAppVersion()
      .then((ver) => {
        if (active && ver) setAppVersion(ver);
      })
      .catch(() => {});

    // Silent background check once on startup (no toast noise on offline LAN)
    void desktopApi
      .checkForUpdate()
      .then((res) => {
        if (active) {
          setUpdateInfo(res);
          setUpdateError(null);
        }
      })
      .catch(() => {});

    let unlisten: (() => void) | undefined;
    void listen<UpdateDownloadProgress>('update-download-progress', (event) => {
      if (active) {
        setDownloadProgress(event.payload);
      }
    }).then((fn) => {
      if (active) {
        unlisten = fn;
      } else {
        fn();
      }
    });

    return () => {
      active = false;
      if (unlisten) unlisten();
    };
  }, []);

  const handleRefresh = async () => {
    setRefreshing(true);
    try {
      await desktopApi.refreshLiveStatus(true);
      await loadDashboard();
    } catch (err) {
      message.error(err instanceof Error ? err.message : String(err));
    } finally {
      setRefreshing(false);
    }
  };

  const handleOneClickInstall = async () => {
    setInstallingPrinter(true);
    try {
      const resMsg = await desktopApi.oneClickSetupPrinter(data?.config.printer_name);
      message.success(resMsg);
      await loadPrinters();
      const latest = await desktopApi.getDashboard();
      setData(latest);
      form.setFieldsValue(latest.config);
    } catch (err) {
      message.error(err instanceof Error ? err.message : String(err));
    } finally {
      setInstallingPrinter(false);
    }
  };

  const handleJobAction = async (jobId: number, action: 'pause' | 'resume' | 'cancel') => {
    try {
      await desktopApi.controlPrintJob(jobId, action);
      message.success(
        action === 'cancel' ? `已取消 #${jobId}` : action === 'pause' ? `已暂停 #${jobId}` : `已继续 #${jobId}`,
      );
      await loadDashboard();
    } catch (err) {
      message.error(err instanceof Error ? err.message : String(err));
    }
  };

  const handleQueueAction = async (action: 'pause' | 'resume' | 'purge') => {
    try {
      await desktopApi.controlPrinterQueue(action);
      message.success(
        action === 'pause' ? '队列已暂停' : action === 'resume' ? '队列已恢复' : '队列已清空',
      );
      await loadDashboard();
    } catch (err) {
      message.error(err instanceof Error ? err.message : String(err));
    }
  };

  const handleAbortTransfer = async () => {
    try {
      const ok = await desktopApi.abortActiveTransfer();
      message.info(ok ? '已中止当前传输' : '当前无传输中的任务');
      await loadDashboard();
    } catch (err) {
      message.error(err instanceof Error ? err.message : String(err));
    }
  };

  const handleToggleNotify = async () => {
    const next = !data?.notify_when_idle;
    try {
      await desktopApi.setNotifyWhenIdle(next);
      message.info(next ? '已开启空闲提醒' : '已关闭空闲提醒');
      await loadDashboard();
    } catch (err) {
      message.error(err instanceof Error ? err.message : String(err));
    }
  };

  const handleToggleAutoPause = async (checked: boolean) => {
    if (!data) return;
    try {
      const updated = await desktopApi.saveConfig({
        ...data.config,
        auto_pause_when_busy: checked,
      });
      form.setFieldsValue(updated);
      await loadDashboard();
    } catch (err) {
      message.error(err instanceof Error ? err.message : String(err));
    }
  };

  const handleSaveConfig = async () => {
    try {
      const values = await form.validateFields();
      setSavingCfg(true);
      const merged: AppConfig = {
        ...(data?.config ?? values),
        ...values,
        token: (values.token ?? '').trim(),
        github_proxy: (values.github_proxy ?? '').trim(),
      };
      const saved = await desktopApi.saveConfig(merged);
      form.setFieldsValue(saved);
      message.success('设置已生效');
      await desktopApi.refreshLiveStatus(true);
      await loadDashboard();
    } catch (err) {
      if (err instanceof Error) message.error(err.message);
      else if (typeof err === 'string') message.error(err);
    } finally {
      setSavingCfg(false);
    }
  };

  const handleCheckUpdate = async () => {
    setCheckingUpdate(true);
    setUpdateError(null);
    try {
      const res = await desktopApi.checkForUpdate();
      setUpdateInfo(res);
      if (res.has_update) {
        message.info(`发现新版本 v${res.latest_version}`);
      } else {
        message.success('当前已是最新版本');
      }
    } catch (err) {
      const msg = err instanceof Error ? err.message : String(err);
      setUpdateError(msg);
      message.error(msg);
    } finally {
      setCheckingUpdate(false);
    }
  };

  const handleInstallUpdate = async () => {
    if (!updateInfo) return;
    if (!updateInfo.download_url || !updateInfo.asset_name) {
      await desktopApi.openExternalUrl(updateInfo.html_url || GITHUB_RELEASES_URL);
      return;
    }
    setDownloadingUpdate(true);
    setUpdateError(null);
    setDownloadProgress({ downloaded: 0, total: updateInfo.asset_size ?? 0, percent: 0, stage: 'connecting' });
    try {
      await desktopApi.installGithubUpdate(updateInfo.download_url, updateInfo.asset_name);
      message.success('更新安装完成，正在启动新版本...');
    } catch (err) {
      const msg = err instanceof Error ? err.message : String(err);
      setUpdateError(msg);
      message.error(msg);
    } finally {
      setDownloadingUpdate(false);
    }
  };

  const handleOpenExternal = async (url: string) => {
    try {
      await desktopApi.openExternalUrl(url);
    } catch (err) {
      message.error(err instanceof Error ? err.message : String(err));
    }
  };

  const handleDiagnostics = async () => {
    setDiagLoading(true);
    try {
      setDiag(await desktopApi.runDiagnostics());
    } catch (err) {
      message.error(err instanceof Error ? err.message : String(err));
    } finally {
      setDiagLoading(false);
    }
  };

  const handleClearHistory = async () => {
    try {
      await desktopApi.clearLocalHistory();
      await loadDashboard();
    } catch (err) {
      message.error(err instanceof Error ? err.message : String(err));
    }
  };

  const live = data?.live;
  const queue = data?.queue;
  const transfer = data?.transfer;
  const info = live?.device_info;
  const modelName = info?.model_name || 'Brother DCP-7195DW';
  const currentPrinter = printers.find((p) => p.name === queue?.printer_name);
  const needsDriverFix =
    queue?.printer_found &&
    currentPrinter &&
    /universal print|microsoft print to pdf|ipp class|virtual print|point and print/i.test(
      currentPrinter.driver_name,
    );

  const badge = live
    ? compactStatusLabel(live.activity, live.raw_status_text, live.relay_connected)
    : { text: '连接中', color: 'default' };

  const statsTooltip = [
    info?.total_pages != null ? `总印张：${info.total_pages.toLocaleString()} 页` : null,
    info?.scan_pages != null ? `扫描：${info.scan_pages.toLocaleString()} 页` : null,
    live?.checked_at ? `刷新于 ${live.checked_at}` : null,
  ]
    .filter(Boolean)
    .join(' · ');

  return (
    <div className="minimal-shell">
      {/* 1. Ultra-clean single-row header */}
      <div className="top-header">
        <Space size={8} style={{ minWidth: 0 }}>
          <span
            className={`status-dot ${
              live ? dotClassForActivity(live.activity, live.severity) : 'offline'
            }`}
          />
          <Typography.Text strong ellipsis style={{ fontSize: 15 }}>
            {modelName}
          </Typography.Text>
          <Tooltip title={live?.display_text}>
            <Tag color={badge.color} style={{ margin: 0, borderRadius: 999 }}>
              {badge.text}
            </Tag>
          </Tooltip>
        </Space>

        <Space size={2}>
          {live?.relay_connected && live.relay_latency_ms != null && (
            <Typography.Text type="secondary" style={{ fontSize: 11, marginRight: 4 }}>
              {live.relay_latency_ms}ms
            </Typography.Text>
          )}
          <Tooltip title={data?.notify_when_idle ? '空闲提醒：已开启（点击关闭）' : '打印机空闲时通知我'}>
            <Button
              type="text"
              size="small"
              icon={
                data?.notify_when_idle ? (
                  <BellFilled style={{ color: '#1677ff' }} />
                ) : (
                  <BellOutlined />
                )
              }
              onClick={() => void handleToggleNotify()}
            />
          </Tooltip>
          <Tooltip title="刷新状态">
            <Button
              type="text"
              size="small"
              icon={<ReloadOutlined spin={refreshing} />}
              onClick={() => void handleRefresh()}
            />
          </Tooltip>
          <Tooltip title={updateInfo?.has_update ? `发现新版本 v${updateInfo.latest_version}` : '修复与设置'}>
            <Badge dot={!!updateInfo?.has_update} offset={[-3, 4]}>
              <Button
                type="text"
                size="small"
                icon={<SettingOutlined />}
                onClick={() => setDrawerOpen(true)}
              />
            </Badge>
          </Tooltip>
        </Space>
      </div>

      {/* 2. Slim consumables + anti-collision controls strip */}
      <div className="meta-strip">
        <Tooltip title={statsTooltip || undefined}>
          <Space size={12} style={{ color: '#475569' }}>
            {info?.toner_percent != null && (
              <Space size={5}>
                <span>墨粉 {info.toner_percent}%</span>
                <span className="mini-bar">
                  <span
                    style={{
                      width: `${info.toner_percent}%`,
                      background: info.toner_percent <= 15 ? '#ef4444' : '#1677ff',
                    }}
                  />
                </span>
              </Space>
            )}
            {info?.drum_percent != null && (
              <span style={{ color: info.drum_percent <= 5 ? '#d97706' : '#64748b' }}>
                硒鼓 {info.drum_percent}%
              </span>
            )}
            {info?.toner_percent == null && info?.drum_percent == null && (
              <span>{live?.relay_connected ? '已就绪' : live?.relay_error || '等待连接...'}</span>
            )}
          </Space>
        </Tooltip>

        <Space size={10}>
          <Tooltip title="他人正在扫描/打印时自动暂缓队列，空闲后自动发送">
            <Space size={5}>
              <span style={{ color: '#64748b' }}>忙时暂缓</span>
              <Switch
                size="small"
                checked={!!data?.config.auto_pause_when_busy}
                onChange={(v) => void handleToggleAutoPause(v)}
              />
            </Space>
          </Tooltip>
          {queue?.printer_found &&
            (queue.printer_paused ? (
              <Button
                size="small"
                type="primary"
                icon={<PlayCircleOutlined />}
                onClick={() => void handleQueueAction('resume')}
              >
                恢复队列
              </Button>
            ) : (
              <Button
                size="small"
                icon={<PauseCircleOutlined />}
                onClick={() => void handleQueueAction('pause')}
              >
                暂停队列
              </Button>
            ))}
        </Space>
      </div>

      {/* Contextual banners (only shown when actually needed) */}
      {data && (!queue?.printer_found || needsDriverFix) && (
        <Alert
          type={needsDriverFix ? 'warning' : 'info'}
          showIcon
          style={{ borderRadius: 10, padding: '8px 12px' }}
          message={needsDriverFix ? '当前驱动不兼容，请一键修复' : '本机尚未安装远程打印机'}
          action={
            <Button
              size="small"
              type="primary"
              icon={<ThunderboltOutlined />}
              loading={installingPrinter}
              onClick={() => void handleOneClickInstall()}
            >
              一键安装
            </Button>
          }
        />
      )}

      {data?.auto_paused_by_app && (
        <Alert
          type="warning"
          showIcon
          style={{ borderRadius: 10, padding: '6px 12px' }}
          message="机器正被占用，队列已自动暂缓，空闲后自动恢复。"
        />
      )}

      {transfer?.active && (
        <Alert
          type="info"
          showIcon
          style={{ borderRadius: 10, padding: '6px 12px' }}
          message={
            <Flex justify="space-between" align="center" gap={8}>
              <Typography.Text ellipsis style={{ fontSize: 12 }}>
                发送中：{transfer.document_name} · {formatBytes(transfer.bytes_sent)} (
                {formatBytes(transfer.rate_bps)}/s)
              </Typography.Text>
              <Popconfirm
                title="中断当前打印流？"
                onConfirm={() => void handleAbortTransfer()}
                okText="断流"
                cancelText="取消"
              >
                <Button size="small" danger type="link" style={{ padding: 0 }}>
                  紧急断流
                </Button>
              </Popconfirm>
            </Flex>
          }
        />
      )}

      {/* 3. Segmented switch + clean list */}
      <Flex justify="space-between" align="center">
        <Segmented
          size="small"
          value={view}
          onChange={(v) => setView(v as 'queue' | 'history')}
          options={[
            { label: `队列 (${queue?.jobs.length ?? 0})`, value: 'queue' },
            { label: `记录 (${data?.history.length ?? 0})`, value: 'history' },
          ]}
        />

        {view === 'queue' && (queue?.jobs.length ?? 0) > 0 && (
          <Popconfirm
            title="清空队列中全部任务？"
            onConfirm={() => void handleQueueAction('purge')}
            okText="清空"
            cancelText="取消"
          >
            <Button type="text" size="small" danger icon={<ClearOutlined />}>
              清空
            </Button>
          </Popconfirm>
        )}

        {view === 'history' && (data?.history.length ?? 0) > 0 && (
          <Popconfirm title="清空全部记录？" onConfirm={() => void handleClearHistory()}>
            <Button type="text" size="small" icon={<DeleteOutlined />}>
              清空
            </Button>
          </Popconfirm>
        )}
      </Flex>

      {/* Main content list */}
      <div className="list-area">
        {view === 'queue' ? (
          queue && queue.jobs.length > 0 ? (
            queue.jobs.map((job) => (
              <div className="job-row" key={job.job_id}>
                <div style={{ minWidth: 0, flex: 1 }}>
                  <Flex align="center" gap={6}>
                    <Typography.Text strong ellipsis style={{ fontSize: 13 }}>
                      {job.document_name}
                    </Typography.Text>
                    <Tag
                      color={
                        job.is_error
                          ? 'error'
                          : job.is_paused
                            ? 'warning'
                            : job.is_printing
                              ? 'processing'
                              : 'blue'
                      }
                      style={{ margin: 0, fontSize: 11, lineHeight: '18px' }}
                    >
                      {job.status_label}
                    </Tag>
                  </Flex>
                  <Typography.Text type="secondary" style={{ fontSize: 11 }}>
                    #{job.job_id}
                    {job.total_pages > 0 ? ` · ${job.pages_printed}/${job.total_pages} 页` : ''}
                    {job.size_bytes > 0 ? ` · ${formatBytes(job.size_bytes)}` : ''}
                    {job.submitted_at ? ` · ${job.submitted_at}` : ''}
                  </Typography.Text>
                </div>

                <Space size={0}>
                  <Tooltip title={job.is_paused ? '继续' : '暂停'}>
                    <Button
                      type="text"
                      size="small"
                      icon={job.is_paused ? <PlayCircleOutlined /> : <PauseCircleOutlined />}
                      onClick={() =>
                        void handleJobAction(job.job_id, job.is_paused ? 'resume' : 'pause')
                      }
                    />
                  </Tooltip>
                  <Popconfirm
                    title={`取消「${job.document_name}」？`}
                    onConfirm={() => void handleJobAction(job.job_id, 'cancel')}
                    okText="取消"
                    cancelText="返回"
                  >
                    <Tooltip title="取消打印">
                      <Button type="text" size="small" danger icon={<StopOutlined />} />
                    </Tooltip>
                  </Popconfirm>
                </Space>
              </div>
            ))
          ) : (
            <div className="empty-state">
              <PrinterOutlined style={{ fontSize: 28, color: '#cbd5e1' }} />
              <div>当前无排队任务</div>
              <div style={{ fontSize: 12 }}>
                在任意软件按 Ctrl+P / ⌘+P 选择「Brother DCP-7195DW (远程)」即可打印
              </div>
            </div>
          )
        ) : data && data.history.length > 0 ? (
          data.history.map((item) => (
            <div className="job-row" key={item.id}>
              <div style={{ minWidth: 0, flex: 1 }}>
                <Typography.Text ellipsis style={{ fontSize: 13, display: 'block' }}>
                  {item.document_name}
                </Typography.Text>
                <Typography.Text type="secondary" style={{ fontSize: 11 }}>
                  {formatBytes(item.bytes_sent)} · {formatDuration(item.duration_ms)} ·{' '}
                  {item.finished_at}
                </Typography.Text>
              </div>
              {item.status === 'completed' ? (
                <Tag color="success" style={{ margin: 0 }}>
                  已发
                </Tag>
              ) : item.status === 'aborted' ? (
                <Tag color="warning" style={{ margin: 0 }}>
                  已中止
                </Tag>
              ) : (
                <Tooltip title={item.error_message || '发送失败'}>
                  <Tag color="error" style={{ margin: 0 }}>
                    失败
                  </Tag>
                </Tooltip>
              )}
            </div>
          ))
        ) : (
          <div className="empty-state">
            <div>暂无本机打印记录</div>
          </div>
        )}
      </div>

      {/* Low-frequency maintenance & settings hidden inside a clean Drawer */}
      <Drawer
        title="工具与设置"
        open={drawerOpen}
        onClose={() => setDrawerOpen(false)}
        width={360}
        styles={{ body: { padding: 16 } }}
      >
        <div className="drawer-stack">
          {/* Section 1: Quick actions with aligned grid */}
          <div className="drawer-section">
            <div className="drawer-section-head" style={{ marginBottom: 8 }}>
              <span className="drawer-section-title">本机打印机</span>
              {queue?.printer_found && (
                <Tag color="success" style={{ margin: 0, fontSize: 11 }}>
                  已就绪
                </Tag>
              )}
            </div>
            <Button
              type="primary"
              block
              icon={<ThunderboltOutlined />}
              loading={installingPrinter}
              onClick={() => void handleOneClickInstall()}
            >
              一键安装 / 修复打印机
            </Button>
            <div className="action-grid-2">
              <Button
                size="small"
                block
                icon={<GlobalOutlined />}
                disabled={!live?.relay_connected}
                onClick={() => void desktopApi.openPrinterWebPage()}
              >
                原厂状态页
              </Button>
              <Button
                size="small"
                block
                icon={<UnorderedListOutlined />}
                disabled={!queue?.printer_found}
                onClick={() => void desktopApi.openSystemQueue()}
              >
                系统打印队列
              </Button>
            </div>
          </div>

          {/* Section 2: Three-stage link diagnostics */}
          <div className="drawer-section">
            <div className="drawer-section-head">
              <span className="drawer-section-title">连接自检</span>
              <Button
                size="small"
                type="link"
                style={{ padding: 0, height: 'auto', fontSize: 12 }}
                icon={<RadarChartOutlined />}
                loading={diagLoading}
                onClick={() => void handleDiagnostics()}
              >
                立即检测
              </Button>
            </div>

            {diag ? (
              <div className="diag-list">
                <div className="diag-row">
                  <span style={{ color: '#475569' }}>本机端口 (127.0.0.1:{diag.local_print_port})</span>
                  <Tag color={diag.local_print_listening ? 'success' : 'error'} style={{ margin: 0 }}>
                    {diag.local_print_listening ? '监听正常' : '异常'}
                  </Tag>
                </div>
                <div className="diag-row">
                  <span style={{ color: '#475569' }}>Linux 中转通道</span>
                  <Tooltip title={diag.relay_message}>
                    <Tag color={diag.relay_ok ? 'success' : 'error'} style={{ margin: 0 }}>
                      {diag.relay_ok ? `正常 · ${diag.relay_latency_ms ?? '-'}ms` : '未连通'}
                    </Tag>
                  </Tooltip>
                </div>
                <div className="diag-row">
                  <span style={{ color: '#475569' }}>打印机 9100 / 80</span>
                  <Tooltip
                    title={
                      diag.printer_print_ok
                        ? diag.printer_http_message
                        : diag.printer_print_message
                    }
                  >
                    <Tag
                      color={diag.printer_print_ok && diag.printer_http_ok ? 'success' : 'error'}
                      style={{ margin: 0 }}
                    >
                      {diag.printer_print_ok && diag.printer_http_ok ? '双端口畅通' : '连接异常'}
                    </Tag>
                  </Tooltip>
                </div>
              </div>
            ) : (
              <Typography.Text type="secondary" style={{ fontSize: 12 }}>
                无法打印时点右上角「立即检测」，逐段核验本机、中转与打印机连通状态。
              </Typography.Text>
            )}
          </div>

          {/* Section 3: GitHub Software Update */}
          <div className="drawer-section">
            <div className="drawer-section-head">
              <span className="drawer-section-title">软件更新</span>
              <Button
                size="small"
                type="link"
                style={{ padding: 0, height: 'auto', fontSize: 12 }}
                icon={<SyncOutlined spin={checkingUpdate} />}
                disabled={downloadingUpdate}
                onClick={() => void handleCheckUpdate()}
              >
                {checkingUpdate ? '检查中' : '检查更新'}
              </Button>
            </div>

            <div className="diag-list">
              <div className="diag-row">
                <span style={{ color: '#475569' }}>当前版本</span>
                {updateInfo?.has_update ? (
                  <Tag color="processing" style={{ margin: 0 }}>
                    v{appVersion} → v{updateInfo.latest_version}
                  </Tag>
                ) : updateInfo ? (
                  <Tag color="success" style={{ margin: 0 }}>
                    v{appVersion} · 最新
                  </Tag>
                ) : (
                  <Tag style={{ margin: 0 }}>v{appVersion}</Tag>
                )}
              </div>

              <div className="diag-row">
                <span style={{ color: '#64748b' }}>更新来源</span>
                <Button
                  type="link"
                  size="small"
                  style={{ padding: 0, height: 'auto', fontSize: 12 }}
                  icon={<ExportOutlined />}
                  iconPosition="end"
                  onClick={() =>
                    void handleOpenExternal(updateInfo?.html_url || GITHUB_RELEASES_URL)
                  }
                >
                  GitHub Releases
                </Button>
              </div>
            </div>

            {updateInfo?.has_update && updateInfo.release_notes && !downloadingUpdate && (
              <div className="update-notes">{updateInfo.release_notes}</div>
            )}

            {downloadingUpdate && downloadProgress && (
              <div className="update-progress-box">
                <Progress
                  percent={downloadProgress.percent}
                  size="small"
                  status={downloadProgress.stage === 'launching' ? 'success' : 'active'}
                  style={{ margin: 0 }}
                />
                <div className="update-sub-row" style={{ marginTop: 0 }}>
                  <span>
                    {downloadProgress.stage === 'connecting'
                      ? '正在连接 GitHub...'
                      : downloadProgress.stage === 'installing'
                        ? '正在解压并覆盖安装新版本...'
                        : downloadProgress.stage === 'launching'
                          ? '安装完成，正在重启到新版本...'
                          : '正在下载安装包'}
                  </span>
                  <span>
                    {downloadProgress.total > 0
                      ? `${formatBytes(downloadProgress.downloaded)} / ${formatBytes(downloadProgress.total)}`
                      : formatBytes(downloadProgress.downloaded)}
                  </span>
                </div>
              </div>
            )}

            {updateInfo?.has_update && !downloadingUpdate && (
              <Button
                type="primary"
                size="small"
                block
                style={{ marginTop: 10 }}
                icon={<CloudDownloadOutlined />}
                onClick={() => void handleInstallUpdate()}
              >
                {updateInfo.download_url
                  ? `下载并更新 v${updateInfo.latest_version}${
                      updateInfo.asset_size ? ` (${formatBytes(updateInfo.asset_size)})` : ''
                    }`
                  : `前往 GitHub 下载 v${updateInfo.latest_version}`}
              </Button>
            )}

            {updateError && (
              <Typography.Text
                type="danger"
                style={{ display: 'block', fontSize: 11.5, marginTop: 8, lineHeight: 1.45 }}
              >
                {updateError}
              </Typography.Text>
            )}
          </div>

          {/* Section 4: Collapsible advanced network settings */}
          <Collapse
            size="small"
            style={{ background: '#f8fafc', borderColor: '#eef2f7', borderRadius: 10 }}
            items={[
              {
                key: 'advanced',
                label: (
                  <span style={{ fontSize: 12, color: '#475569', fontWeight: 500 }}>
                    高级网络设置（正常使用无需修改）
                  </span>
                ),
                children: (
                  <Form form={form} layout="vertical" size="small">
                    <Row gutter={8}>
                      <Col span={16}>
                        <Form.Item name="relay_host" label="Linux IP" rules={[{ required: true }]}>
                          <Input />
                        </Form.Item>
                      </Col>
                      <Col span={8}>
                        <Form.Item name="relay_port" label="端口" rules={[{ required: true }]}>
                          <InputNumber min={1} max={65535} style={{ width: '100%' }} />
                        </Form.Item>
                      </Col>
                    </Row>
                    <Form.Item name="token" label="密钥 Token（选填）">
                      <Input.Password placeholder="服务端开启免密时留空即可" allowClear />
                    </Form.Item>
                    <Row gutter={8}>
                      <Col span={12}>
                        <Form.Item name="local_print_port" label="本地打印端口">
                          <InputNumber min={1024} max={65535} style={{ width: '100%' }} />
                        </Form.Item>
                      </Col>
                      <Col span={12}>
                        <Form.Item name="local_http_port" label="状态页端口">
                          <InputNumber min={1024} max={65535} style={{ width: '100%' }} />
                        </Form.Item>
                      </Col>
                    </Row>
                    <Form.Item label="关联本机打印机" style={{ marginBottom: 10 }}>
                      <div style={{ display: 'flex', gap: 6, width: '100%' }}>
                        <Form.Item name="printer_name" noStyle>
                          <Select
                            allowClear
                            style={{ flex: 1, minWidth: 0 }}
                            popupMatchSelectWidth={false}
                            options={printers.map((p) => ({
                              value: p.name,
                              label: p.name,
                            }))}
                          />
                        </Form.Item>
                        <Button
                          style={{ flexShrink: 0 }}
                          icon={<ReloadOutlined />}
                          onClick={() => void loadPrinters()}
                        />
                      </div>
                    </Form.Item>
                    <Row gutter={8}>
                      <Col span={12}>
                        <Form.Item name="poll_interval_secs" label="刷新间隔 (秒)">
                          <InputNumber min={2} max={60} style={{ width: '100%' }} />
                        </Form.Item>
                      </Col>
                      <Col span={12}>
                        <Form.Item
                          name="minimize_to_tray"
                          label="关闭缩进托盘"
                          valuePropName="checked"
                        >
                          <Switch />
                        </Form.Item>
                      </Col>
                    </Row>
                    <Form.Item
                      name="github_proxy"
                      label="GitHub 下载加速前缀（选填）"
                      tooltip="国内下载更新包较慢时可填写镜像前缀，例如 https://gh-proxy.com/ ，留空则直连 GitHub"
                    >
                      <Input placeholder="留空直连，如 https://gh-proxy.com/" allowClear />
                    </Form.Item>
                    <Button
                      type="primary"
                      block
                      loading={savingCfg}
                      onClick={() => void handleSaveConfig()}
                    >
                      保存并生效
                    </Button>
                  </Form>
                ),
              },
            ]}
          />
        </div>
      </Drawer>
    </div>
  );
};
