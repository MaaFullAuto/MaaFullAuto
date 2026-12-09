(() => {
  'use strict';

  const { el, clear, icon, toast, closeDrawer, closeModal } = window.PlannerUI;
  const { call, subscribeLogs, isPreview } = window.PlannerRpc;

  const NAV_ITEMS = [
    { id: 'overview', label: '控制台', icon: 'dashboard', hint: '实时状态 · 一键运行 · 临时调度与覆盖' },
    { id: 'planning', label: '排期与队列', icon: 'calendar', hint: '定时排期表与串行轮转队列' },
    { id: 'accounts', label: '账号与方案', icon: 'users', hint: '账号档案 · 森空岛认证 · 任务方案与策略' },
    { id: 'system', label: '日志与系统', icon: 'terminal', hint: '实时日志流 · 核心配置 · 自启动与通知' },
  ];

  const appState = {
    view: 'overview',
    theme: 'dark',
    sseStatus: 'connecting',
    loading: false,
    status: null,
    summary: null,
    emulators: [],
    alerts: [],
    overrides: [],
    followups: [],
    liveQueue: { emulators: [] },
    sklandCheckin: null,
    arkgachaStatus: null,
    dailyStatus: {},
    dailyNext: {},
    orundum: {},
    logs: [],
    logsHasMore: false,
    logsOldestCursor: null,
    logChannel: '',
    logLevel: '',
    logQuery: '',
    openDetails: {},
    kvModes: {},
    planningDraft: null,
    planningRenames: {},
    planningDirty: false,
    selectedAccount: null,
    accountTab: 'profile',
    accountDraft: null,
    accountOrigName: null,
    accountCopyFrom: null,
    accountCreating: false,
    accountSchemeRenames: {},
    accountSavedAuthPath: null,
    accountDirty: false,
    accountHistory: null,
    systemTab: 'logs',
    settingsDraft: null,
    settingsDirty: false,
    startup: null,
    integrations: null,
    render: () => {},
    refreshAll: async () => {},
    loadLogs: async () => {},
    loadAccountHistory: async () => {},
    loadSystemExtras: async () => {},
  };

  let shell = null;
  let lastOverviewFingerprint = null;
  let lastLogsFingerprint = null;

  function applyTheme(theme) {
    appState.theme = theme === 'light' ? 'light' : 'dark';
    document.documentElement.setAttribute('data-theme', appState.theme);
    try {
      window.localStorage.setItem('maa-fullauto-theme', appState.theme);
    } catch (_) {}
  }

  function initTheme() {
    try {
      const saved =
        window.localStorage.getItem('maa-fullauto-theme') ||
        window.localStorage.getItem('maa-planner-theme');
      if (saved === 'light' || saved === 'dark') {
        applyTheme(saved);
        return;
      }
    } catch (_) {}
    applyTheme('dark');
  }

  function syncViewFromHash() {
    const hash = window.location.hash.replace(/^#/, '');
    if (NAV_ITEMS.some((n) => n.id === hash)) {
      appState.view = hash;
    }
  }

  async function safeCall(method, params, fallback) {
    try {
      return await call(method, params);
    } catch (_) {
      return fallback;
    }
  }

  function isEditingInContent() {
    if (!shell || !shell.contentWrap) return false;
    const active = document.activeElement;
    if (!active || !shell.contentWrap.contains(active)) return false;
    return ['INPUT', 'TEXTAREA', 'SELECT'].includes(active.tagName);
  }

  function overviewFingerprint() {
    return JSON.stringify({
      status: appState.status
        ? {
            pid: appState.status.pid,
            draining: appState.status.draining,
            config_valid: appState.status.config_valid,
            emulator_startup_pending: appState.status.emulator_startup_pending,
            revision: appState.status.revision,
            active_runs: appState.status.active_runs,
          }
        : null,
      emulators: appState.emulators,
      alerts: appState.alerts,
      overrides: appState.overrides,
      followups: appState.followups,
      liveQueue: appState.liveQueue,
      sklandCheckin: appState.sklandCheckin,
      arkgachaStatus: appState.arkgachaStatus,
      dailyStatus: appState.dailyStatus,
      dailyNext: appState.dailyNext,
      orundum: appState.orundum,
      profiles: ((appState.summary && appState.summary.profiles) || []).map((p) => ({
        name: p.name,
        enabled: p.enabled,
        lastResult: p.lastResult,
        lastLogin: p.lastLogin,
      })),
    });
  }

  function logsFingerprint() {
    const first = appState.logs && appState.logs[0];
    const last = appState.logs && appState.logs[appState.logs.length - 1];
    return JSON.stringify({
      len: (appState.logs || []).length,
      first: first ? first.sequence : null,
      last: last ? last.sequence : null,
      hasMore: appState.logsHasMore,
      channel: appState.logChannel,
      level: appState.logLevel,
      query: appState.logQuery,
    });
  }

  function mountShell() {
    const mount = document.getElementById('app');
    if (!mount) return null;
    clear(mount);

    const navButtons = {};
    const navBadges = {};
    const sseDot = el('span', { class: 'dot err' });
    const sseLabel = el('span', { text: '正在重连事件流…' });
    const themeBtn = el('button', {
      class: 'btn sm flex-1',
      type: 'button',
      onClick: () => {
        applyTheme(appState.theme === 'dark' ? 'light' : 'dark');
        syncShell();
      },
    });
    const topbarTitle = el('h1', { class: 'page-title', text: '' });
    const topbarHint = el('span', { class: 'page-hint', text: '' });
    const contentWrap = el('div', { class: 'content' });

    const sidebar = el(
      'aside',
      { class: 'sidebar' },
      el(
        'div',
        { class: 'brand' },
        el('div', { class: 'brand-mark', text: 'FA' }),
        el(
          'div',
          null,
          el('div', { class: 'brand-title', text: 'MAA Full Auto' }),
          el('div', { class: 'brand-sub', text: isPreview() ? '离线预览模式' : '战术调度控制台' }),
        ),
      ),
      el(
        'nav',
        { class: 'nav' },
        NAV_ITEMS.map((item) => {
          const badge = el('span', { class: 'nav-badge', style: 'display:none', text: '' });
          const btn = el(
            'button',
            {
              type: 'button',
              class: 'nav-item',
              onClick: () => {
                if (appState.view !== item.id) {
                  appState.view = item.id;
                  window.location.hash = item.id;
                  appState.render();
                  if (item.id === 'system' && appState.systemTab === 'logs' && appState.logs.length === 0) {
                    appState.loadLogs(false);
                  }
                  if (item.id === 'system' && appState.systemTab === 'startup') {
                    appState.loadSystemExtras();
                  }
                }
              },
            },
            icon(item.icon, 16),
            el('span', { text: item.label }),
            badge,
          );
          navButtons[item.id] = btn;
          navBadges[item.id] = badge;
          return btn;
        }),
      ),
      el(
        'div',
        { class: 'sidebar-foot' },
        el('div', { class: 'daemon-pill' }, sseDot, sseLabel),
        el(
          'div',
          { class: 'sidebar-tools' },
          themeBtn,
          el(
            'button',
            {
              class: 'btn sm flex-1',
              type: 'button',
              onClick: () => appState.refreshAll({ manual: true }),
            },
            icon('refresh', 14),
            '刷新',
          ),
        ),
      ),
    );

    const main = el(
      'main',
      { class: 'main' },
      el(
        'header',
        { class: 'topbar' },
        el(
          'div',
          { class: 'topbar-left' },
          topbarTitle,
          topbarHint,
          isPreview() ? el('span', { class: 'preview-ribbon', text: 'PREVIEW' }) : null,
        ),
        el(
          'div',
          { class: 'topbar-right' },
          el(
            'button',
            {
              class: 'btn primary sm',
              type: 'button',
              onClick: () => window.PlannerViewsDashboard.openDispatchDrawer(appState, { mode: 'run' }),
            },
            icon('bolt', 14),
            '快速调度',
          ),
          el(
            'button',
            { class: 'btn sm', type: 'button', onClick: () => appState.refreshAll({ manual: true }) },
            icon('refresh', 14),
            '同步',
          ),
        ),
      ),
      contentWrap,
    );

    mount.appendChild(sidebar);
    mount.appendChild(main);
    return { navButtons, navBadges, sseDot, sseLabel, themeBtn, topbarTitle, topbarHint, contentWrap };
  }

  function syncShell() {
    if (!shell) return;
    const activeNav = NAV_ITEMS.find((n) => n.id === appState.view) || NAV_ITEMS[0];
    const activeRunsCount = (appState.status && appState.status.active_runs && appState.status.active_runs.length) || 0;
    const alertsCount = (appState.alerts || []).filter((a) => a.active !== false).length;

    NAV_ITEMS.forEach((item) => {
      const btn = shell.navButtons[item.id];
      const badge = shell.navBadges[item.id];
      btn.className = `nav-item ${appState.view === item.id ? 'active' : ''}`;
      if (item.id === 'overview' && activeRunsCount > 0) {
        badge.className = 'nav-badge';
        badge.textContent = String(activeRunsCount);
        badge.style.display = '';
      } else if (item.id === 'system' && alertsCount > 0) {
        badge.className = 'nav-badge alert';
        badge.textContent = String(alertsCount);
        badge.style.display = '';
      } else {
        badge.style.display = 'none';
      }
    });

    shell.sseDot.className = `dot ${
      appState.sseStatus === 'live' ? 'ok' : appState.sseStatus === 'preview' ? 'warn' : 'err'
    }`;
    shell.sseLabel.textContent =
      appState.sseStatus === 'live'
        ? '实时事件已连接'
        : appState.sseStatus === 'preview'
          ? '预览数据引擎'
          : '正在重连事件流…';

    clear(shell.themeBtn);
    shell.themeBtn.appendChild(icon(appState.theme === 'dark' ? 'sun' : 'moon', 14));
    shell.themeBtn.appendChild(document.createTextNode(appState.theme === 'dark' ? '浅色' : '深色'));

    shell.topbarTitle.textContent = activeNav.label;
    shell.topbarHint.textContent = activeNav.hint;
  }

  function renderContent() {
    if (!shell) return;
    const prevScrollY = window.scrollY;
    let viewNode;
    if (appState.view === 'planning') {
      viewNode = window.PlannerViewsPlanning.renderPlanning(appState);
    } else if (appState.view === 'accounts') {
      viewNode = window.PlannerViewsAccounts.renderAccounts(appState);
    } else if (appState.view === 'system') {
      viewNode = window.PlannerViewsSystem.renderSystem(appState);
    } else {
      viewNode = window.PlannerViewsDashboard.renderDashboard(appState);
      lastOverviewFingerprint = overviewFingerprint();
    }
    if (appState.view === 'system' && appState.systemTab === 'logs') {
      lastLogsFingerprint = logsFingerprint();
    }
    clear(shell.contentWrap);
    shell.contentWrap.appendChild(viewNode);
    if (prevScrollY > 0) {
      window.scrollTo(0, prevScrollY);
    }
  }

  appState.render = () => {
    if (!shell) shell = mountShell();
    syncShell();
    renderContent();
  };

  appState.loadLogs = async (loadMore = false, opts = {}) => {
    const background = Boolean(opts && opts.background);
    try {
      const params = { order: 'newest', limit: 120 };
      if (appState.logChannel) params.channel = appState.logChannel;
      if (loadMore && appState.logsOldestCursor) params.before = appState.logsOldestCursor;
      const res = await call('logs.list', params);
      const entries = (res && res.entries) || [];
      if (loadMore) {
        appState.logs = [...appState.logs, ...entries];
      } else {
        appState.logs = entries;
      }
      appState.logsHasMore = Boolean(res && (res.hasMore ?? res.has_more));
      appState.logsOldestCursor = (res && (res.nextBefore || res.next_before)) || null;
      const fp = logsFingerprint();
      if (background && fp === lastLogsFingerprint) return;
      lastLogsFingerprint = fp;
      if (
        appState.view === 'system' &&
        appState.systemTab === 'logs' &&
        window.PlannerViewsSystem &&
        typeof window.PlannerViewsSystem.patchLogStream === 'function' &&
        window.PlannerViewsSystem.patchLogStream(appState)
      ) {
        syncShell();
        return;
      }
      if (!background || !isEditingInContent()) {
        appState.render();
      }
    } catch (err) {
      if (!background) toast(`加载日志失败：${err.message}`, 'err');
    }
  };

  appState.loadAccountHistory = async (profile) => {
    appState.accountHistory = null;
    appState.render();
    try {
      appState.accountHistory = await call('account.history', { profile, offset: 0, limit: 30 });
    } catch (err) {
      appState.accountHistory = { history: [], logFiles: [] };
      toast(`加载历史失败：${err.message}`, 'err');
    }
    appState.render();
  };

  appState.loadSystemExtras = async () => {
    const [startup, integrations] = await Promise.all([
      safeCall('startup.get', {}, { enabled: false }),
      call('integrations.get', {}).catch((err) => ({ error: err.message })),
    ]);
    appState.startup = startup;
    appState.integrations = integrations;
    appState.render();
  };

  appState.refreshAll = async (opts = {}) => {
    if (appState.loading) return;
    const background = Boolean(opts && opts.background);
    const manual = Boolean(opts && opts.manual);
    appState.loading = true;
    try {
      const [status, summary, emulators, alerts, ovRes, fuRes, qRes, ckRes, agRes] = await Promise.all([
        call('daemon.status', {}),
        call('config.summary', {}),
        safeCall('emulator.list', {}, []),
        safeCall('alert.list', { active_only: true }, []),
        safeCall('daily.override.list', {}, { overrides: [] }),
        safeCall('daily.followup.list', {}, { followups: [] }),
        safeCall('queue.list', {}, { emulators: [] }),
        safeCall('skland.checkin.status', {}, null),
        safeCall('arkgacha.upload.status', {}, null),
      ]);
      const hadSummary = Boolean(appState.summary);
      appState.status = status;
      appState.summary = summary;
      appState.emulators = Array.isArray(emulators) ? emulators : [];
      appState.alerts = Array.isArray(alerts) ? alerts : [];
      appState.overrides = (ovRes && ovRes.overrides) || [];
      appState.followups = (fuRes && fuRes.followups) || [];
      appState.liveQueue = qRes && Array.isArray(qRes.emulators) ? qRes : { emulators: [] };
      appState.sklandCheckin = ckRes;
      appState.arkgachaStatus = agRes;

      const profiles = (summary && summary.profiles) || [];
      await Promise.all(
        profiles.map(async (p) => {
          const [ds, dn, oru] = await Promise.all([
            safeCall('daily.status', { profile: p.name }, { paused: false, occurrences: [] }),
            p.enabled
              ? safeCall('daily.next', { profile: p.name }, { occurrences: [] })
              : Promise.resolve({ occurrences: [] }),
            safeCall('infrast.orundum.get', { profile: p.name }, { state: 'idle' }),
          ]);
          appState.dailyStatus[p.name] = ds;
          appState.dailyNext[p.name] = dn;
          appState.orundum[p.name] = oru;
        }),
      );

      if (appState.view === 'system' && appState.systemTab === 'logs') {
        await appState.loadLogs(false, { background });
      }
      if (appState.view === 'system' && appState.systemTab === 'startup' && !background) {
        await appState.loadSystemExtras();
      }

      syncShell();

      // Background refreshes must never destroy active editing views, collapse states, or focused inputs.
      if (background && hadSummary) {
        if (appState.view === 'overview') {
          const fp = overviewFingerprint();
          if (fp !== lastOverviewFingerprint && !isEditingInContent()) {
            renderContent();
          }
        }
        // On system/logs, loadLogs already patched the log stream in place.
        // On planning / accounts / system(settings|startup), keep DOM untouched during background refreshes.
      } else if (manual || !hadSummary || !isEditingInContent()) {
        renderContent();
      }
    } catch (err) {
      if (!background) toast(`同步守护进程失败：${err.message}`, 'err');
    } finally {
      appState.loading = false;
    }
  };

  function boot() {
    initTheme();
    syncViewFromHash();
    window.addEventListener('hashchange', () => {
      syncViewFromHash();
      appState.render();
    });
    window.addEventListener('keydown', (ev) => {
      if (ev.key === 'Escape') {
        closeDrawer();
        closeModal();
      } else if (
        ev.key === 'r' &&
        !ev.ctrlKey &&
        !ev.metaKey &&
        !ev.altKey &&
        !['INPUT', 'TEXTAREA', 'SELECT'].includes((document.activeElement && document.activeElement.tagName) || '')
      ) {
        appState.refreshAll({ manual: true });
      }
    });

    let debounceTimer = null;
    subscribeLogs(
      () => {
        if (debounceTimer) window.clearTimeout(debounceTimer);
        debounceTimer = window.setTimeout(() => {
          if (appState.view === 'system' && appState.systemTab === 'logs') {
            appState.loadLogs(false, { background: true });
            safeCall('daemon.status', {}, null).then((st) => {
              if (st) {
                appState.status = st;
                syncShell();
              }
            });
          } else {
            appState.refreshAll({ background: true });
          }
        }, 1200);
      },
      (st) => {
        appState.sseStatus = st;
        syncShell();
      },
    );

    appState.render();
    appState.refreshAll();
    window.setInterval(() => {
      if (!document.hidden) appState.refreshAll({ background: true });
    }, 15000);
  }

  if (document.readyState === 'loading') {
    document.addEventListener('DOMContentLoaded', boot);
  } else {
    boot();
  }
})();
