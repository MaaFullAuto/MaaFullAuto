(() => {
  'use strict';

  const isPreview = () => document.documentElement.hasAttribute('data-preview');

  function makeId(prefix = 'web') {
    if (window.crypto && typeof window.crypto.randomUUID === 'function') {
      return `${prefix}-${window.crypto.randomUUID()}`;
    }
    return `${prefix}-${Date.now()}-${Math.random().toString(16).slice(2, 10)}`;
  }

  function createPreviewBackend() {
    const nowSec = () => Math.floor(Date.now() / 1000);
    let policyDefaults = {};
    try {
      const raw = document.documentElement.getAttribute('data-policy');
      if (raw) policyDefaults = JSON.parse(raw);
    } catch (_) {
      policyDefaults = {};
    }
    const baseNow = nowSec();
    const state = {
      revision: 'preview-rev-001',
      startup: { enabled: true },
      paused: { alpha: false, beta: false, gamma: false },
      orundum: {
        alpha: { state: 'idle', intent: null },
        beta: { state: 'idle', intent: null },
        gamma: { state: 'pending', intent: { id: 'orundum-gamma-1', requested_at: baseNow - 600 } },
      },
      overrides: [
        {
          override_id: 'schedule:complete:beta',
          schedule_id: 'complete',
          profile: 'beta',
          queue: true,
          scheme: null,
          tasks: ['fight', 'recruit', 'credit', 'rewards'],
          policy: { fight: { medicine: 2 } },
          expires_at: baseNow + 14400,
        },
      ],
      followups: [
        {
          followup_id: 'followup-preview-1',
          operation_id: 'followup-preview-1',
          profile: 'gamma',
          condition: 'completed',
          bound: { occurrence_id: 'complete--beta--next' },
          after: { schedule_id: 'complete', profile: 'beta', condition: 'completed' },
          expires_at: baseNow + 18000,
          summary: 'beta 完成后执行 gamma · clearance',
        },
      ],
      activeRuns: [
        {
          profile: 'beta',
          emulator: 'serial',
          scheme: 'complete',
          schedule: 'complete',
          round: 'remaining',
          retryNumber: 0,
          startedAt: baseNow - 142,
          currentTask: '刷图理智',
          finishing: false,
        },
      ],
      alerts: [
        {
          id: 'alert-demo-1',
          active: true,
          profile: 'gamma',
          kind: 'preview_notice',
          message: '预览模式：当前展示模拟数据，所有操作仅在浏览器内存中生效。',
          timestamp: new Date().toISOString(),
        },
      ],
      integrations: {
        revision: 'int-rev-1',
        settings_error: false,
        serverchan: { enabled: true, targets: [{ mask: 'SCT25****9K', status: 'running' }] },
        wecom: {
          enabled: false,
          bot_id: '',
          secret_set: false,
          admins: [],
          routes: {},
          status: 'disabled',
        },
      },
      profiles: [
        {
          id: 'alpha',
          name: 'alpha',
          characterName: '博士A#1001',
          emulatorName: 'serial',
          savedAuthPath: 'C:\\MaaFullAuto\\auth\\alpha.json',
          enabled: true,
          client: 'Official',
          schemes: [
            { id: 'complete', tasks: ['infrast', 'fight', 'recruit', 'credit', 'rewards'] },
            { id: 'partial', tasks: ['infrast'] },
          ],
          configuration: {
            name: 'alpha',
            enabled: true,
            character: '博士A#1001',
            client: 'Official',
            schemes: [
              { id: 'complete', tasks: ['infrast', 'fight', 'recruit', 'credit', 'rewards'] },
              { id: 'partial', tasks: ['infrast'] },
            ],
            infrast: { file: 'C:\\MaaFullAuto\\infrast\\alpha.json', plan_index: 'auto' },
          },
          lastLogin: new Date((baseNow - 7200) * 1000).toISOString(),
          lastResult: 'succeeded',
          runs: [],
        },
        {
          id: 'beta',
          name: 'beta',
          characterName: '博士B#2048',
          emulatorName: 'serial',
          savedAuthPath: 'C:\\MaaFullAuto\\auth\\beta.json',
          enabled: true,
          client: 'Official',
          schemes: [
            { id: 'complete', tasks: ['infrast', 'fight', 'recruit', 'credit', 'rewards'] },
            { id: 'partial', tasks: ['infrast'] },
          ],
          configuration: {
            name: 'beta',
            enabled: true,
            character: '博士B#2048',
            client: 'Official',
            schemes: [
              { id: 'complete', tasks: ['infrast', 'fight', 'recruit', 'credit', 'rewards'] },
              { id: 'partial', tasks: ['infrast'] },
            ],
            infrast: { file: 'C:\\MaaFullAuto\\infrast\\beta.json', plan_index: 'auto' },
          },
          lastLogin: new Date((baseNow - 240) * 1000).toISOString(),
          lastResult: 'running',
          runs: [
            {
              occurrence_id: 'occ-beta-running',
              schedule_id: 'complete',
              scheme: 'complete',
              phase: 'running',
              attempt_id: 'att-beta-1',
              preemptible: false,
            },
          ],
        },
        {
          id: 'gamma',
          name: 'gamma',
          characterName: '博士C#3072',
          emulatorName: 'serial',
          savedAuthPath: 'C:\\MaaFullAuto\\auth\\gamma.json',
          enabled: true,
          client: 'Official',
          schemes: [
            { id: 'complete', tasks: ['infrast', 'fight', 'recruit', 'credit', 'rewards'] },
            { id: 'partial', tasks: ['infrast'] },
            { id: 'event-clear', tasks: ['clearance'] },
          ],
          configuration: {
            name: 'gamma',
            enabled: true,
            character: '博士C#3072',
            client: 'Official',
            schemes: [
              { id: 'complete', tasks: ['infrast', 'fight', 'recruit', 'credit', 'rewards'] },
              { id: 'partial', tasks: ['infrast'] },
              { id: 'event-clear', tasks: ['clearance'] },
            ],
            infrast: { file: 'C:\\MaaFullAuto\\infrast\\gamma.json', plan_index: 'auto' },
          },
          lastLogin: new Date((baseNow - 3600) * 1000).toISOString(),
          lastResult: 'succeeded',
          runs: [],
        },
      ],
      planning: {
        queues: [
          { id: 'serial-complete', accounts: ['alpha', 'beta', 'gamma'], rounds: 2 },
          { id: 'serial-partial', accounts: ['alpha', 'beta', 'gamma'], rounds: 1 },
        ],
        schedules: [
          {
            id: 'partial',
            emulator: 'serial',
            queue: 'serial-partial',
            enabled: true,
            times: ['02:40', '07:40', '15:40', '19:40'],
            weekdays: [1, 2, 3, 4, 5, 6, 7],
            members: [
              { account: 'alpha', scheme: 'partial' },
              { account: 'beta', scheme: 'partial' },
              { account: 'gamma', scheme: 'partial' },
            ],
          },
          {
            id: 'complete',
            emulator: 'serial',
            queue: 'serial-complete',
            enabled: true,
            times: ['12:10', '23:10'],
            weekdays: [1, 2, 3, 4, 5, 6, 7],
            members: [
              { account: 'alpha', scheme: 'complete' },
              { account: 'beta', scheme: 'complete' },
              { account: 'gamma', scheme: 'complete' },
            ],
          },
        ],
      },
      settings: {
        configuration: {
          maintenance: true,
          maintenance_time: '11:00',
          cleanup: true,
          retention: { log_days: 7, history_days: 14, diagnostics_days: 7 },
          execution_timeout: 7200,
          web_host: '127.0.0.1',
          web_port: 8765,
          web_trust_loopback_proxy: false,
          touch_mode: 'MiniTouch',
          core_mode: 'patched',
          mumu: 'C:\\Program Files\\Netease\\MuMu',
          runtime_directory: 'runtimes',
          auth_directory: 'auth',
          advanced: {
            graph_overrides: '',
          },
          ...policyDefaults,
        },
      },
      logs: [
        {
          sequence: 3,
          timestamp: new Date((baseNow - 20) * 1000).toISOString(),
          channel: 'profile:beta',
          level: 'info',
          stage: 'fight',
          message: 'DS-7 已完成 4 次，剩余理智 12（FightStopped: insufficient_sanity）。',
        },
        {
          sequence: 2,
          timestamp: new Date((baseNow - 130) * 1000).toISOString(),
          channel: 'profile:beta',
          level: 'info',
          stage: 'run',
          message: '开始执行「complete」· 日程「complete」· MuMu「serial」· 其它任务轮。',
        },
        {
          sequence: 1,
          timestamp: new Date((baseNow - 400) * 1000).toISOString(),
          channel: 'daemon',
          level: 'info',
          stage: 'startup',
          message: '已加载补丁版 MaaCore v6.23.3+patches.1（全能力模式）。',
        },
      ],
    };

    const bumpRev = () => {
      state.revision = `preview-rev-${Date.now().toString(36)}`;
    };

    const pushLog = (channel, level, message) => {
      const seq = (state.logs[0] ? state.logs[0].sequence : 0) + 1;
      state.logs.unshift({
        sequence: seq,
        timestamp: new Date().toISOString(),
        channel,
        level,
        stage: 'rpc',
        message,
      });
    };

    return async function mockCall(method, params = {}) {
      const t = nowSec();
      switch (method) {
        case 'daemon.status':
          return {
            pid: 3608,
            started_at: new Date((baseNow - 18000) * 1000).toISOString(),
            generation: 'preview-gen',
            draining: false,
            emulator_startup_pending: false,
            config_valid: true,
            revision: state.revision,
            operations: [],
            active_runs: state.activeRuns,
            capabilities: [
              'daily.run',
              'daily.override.set',
              'daily.followup.list',
              'infrast.orundum.request',
            ],
            maintenance_pending: false,
            daily_backend_available: true,
          };
        case 'emulator.list':
          return [
            { name: 'serial', index: 1, running: true, adb_address: '127.0.0.1:16416' },
            { name: 'backup', index: 2, running: false, adb_address: null },
          ];
        case 'config.summary':
          return {
            revision: state.revision,
            profiles: state.profiles,
            orphanProfiles: [],
            planning: state.planning,
            policyDefaults,
            settings: state.settings,
          };
        case 'daily.next': {
          const p = params.profile;
          return {
            revision: state.revision,
            occurrences: [
              {
                occurrence_id: `next-${p}-partial`,
                schedule_id: 'partial',
                profile: p,
                phase: 'pending',
                due_at: t + 2700,
                scheduled_at: t + 2700,
                expires_at: t + 14400,
                state_version: 1,
                scheme: 'partial',
              },
              {
                occurrence_id: `next-${p}-complete`,
                schedule_id: 'complete',
                profile: p,
                phase: 'pending',
                due_at: t + 9000,
                scheduled_at: t + 9000,
                expires_at: t + 28800,
                state_version: 1,
                scheme: 'complete',
              },
            ],
          };
        }
        case 'daily.status': {
          const p = params.profile;
          const prof = state.profiles.find((x) => x.name === p);
          return {
            profile: p,
            paused: !!state.paused[p],
            occurrences: prof && prof.runs ? prof.runs : [],
          };
        }
        case 'daily.pause':
          state.paused[params.profile] = !!params.paused;
          pushLog(params.profile, 'info', params.paused ? '已暂停周期日程。' : '已恢复周期日程。');
          return { profile: params.profile, paused: !!params.paused };
        case 'daily.skip':
          pushLog(params.profile, 'info', `已跳过单次日程 ${params.occurrence_id}。`);
          return { occurrence_id: params.occurrence_id, phase: 'skipped' };
        case 'daily.postpone':
          pushLog(params.profile, 'info', `已推迟日程 ${params.occurrence_id}。`);
          return { occurrence_id: params.occurrence_id, due_at: params.not_before };
        case 'daily.stop':
          state.activeRuns = state.activeRuns.filter((r) => r.profile !== params.profile);
          pushLog(params.profile, 'warn', `已请求停止 ${params.occurrence_id}。`);
          return { accepted: true };
        case 'daily.retry_now':
          pushLog(params.profile, 'info', `已提前触发重试 ${params.occurrence_id}。`);
          return { occurrence_id: params.occurrence_id, phase: 'queued' };
        case 'daily.run':
        case 'schedule.run':
        case 'queue.run': {
          const opId = makeId('op');
          if (params.after) {
            state.followups.push({
              followup_id: opId,
              operation_id: opId,
              profile: params.profile || null,
              condition: params.after.condition || 'completed',
              after: params.after,
              expires_at: params.expires_at,
              summary: `${params.profile || params.schedule_id || params.queue_id}（后置衔接）`,
            });
            pushLog(params.profile || 'daemon', 'info', `已登记后置衔接任务 ${opId}。`);
          } else {
            pushLog(
              params.profile || 'daemon',
              'info',
              `已受理 ${method}${params.preemptible ? '（可让位）' : ''} · ${opId}`,
            );
          }
          return { operation_id: opId, accepted: true };
        }
        case 'daily.override.list':
          return { overrides: state.overrides };
        case 'daily.override.set': {
          const id = `schedule:${params.schedule_id}${params.profile ? `:${params.profile}` : ''}`;
          const item = {
            override_id: id,
            schedule_id: params.schedule_id,
            profile: params.profile || null,
            queue: true,
            scheme: params.scheme || null,
            tasks: params.tasks || null,
            policy: params.policy || null,
            expires_at: params.expires_at || null,
          };
          state.overrides = state.overrides.filter((o) => o.override_id !== id);
          state.overrides.push(item);
          pushLog(params.profile || 'daemon', 'info', `已设置单次覆盖 ${id}。`);
          return item;
        }
        case 'daily.override.clear':
          state.overrides = state.overrides.filter(
            (o) => o.override_id !== params.override_id && o.schedule_id !== params.schedule_id,
          );
          return { cleared: true, override_id: params.override_id || params.schedule_id };
        case 'daily.followup.list':
          return { followups: state.followups };
        case 'daily.followup.cancel':
          state.followups = state.followups.filter(
            (f) => f.followup_id !== params.followup_id && f.operation_id !== params.operation_id,
          );
          return { cancelled: true };
        case 'infrast.orundum.get':
          return state.orundum[params.profile] || { state: 'idle', intent: null };
        case 'infrast.orundum.request':
          state.orundum[params.profile] = {
            state: 'pending',
            intent: { id: makeId('orundum'), requested_at: t },
          };
          pushLog(params.profile, 'info', '已登记搓玉生产切换意图。');
          return state.orundum[params.profile];
        case 'account.history':
          return {
            history: [
              {
                time: new Date((baseNow - 3600) * 1000).toISOString(),
                result: 'succeeded',
                detail: 'attempt preview-att-1 · 5 businesses · 18 verified facts',
              },
            ],
            logs: [],
            nextOffset: null,
            indexedRecords: 1,
            retentionLimit: 200,
            logFiles: [],
          };
        case 'logs.list': {
          const filtered = params.channel
            ? state.logs.filter((l) => l.channel === params.channel)
            : state.logs;
          return { entries: filtered.slice(0, params.limit || 120), hasMore: false };
        }
        case 'alert.list':
          return state.alerts;
        case 'startup.get':
          return state.startup;
        case 'startup.set':
          state.startup = { enabled: !!params.enabled };
          return state.startup;
        case 'integrations.get':
          return state.integrations;
        case 'integrations.save':
          state.integrations.revision = makeId('int');
          if (params.serverchan) state.integrations.serverchan.enabled = params.serverchan.enabled;
          if (params.wecom) {
            state.integrations.wecom.enabled = params.wecom.enabled;
            state.integrations.wecom.bot_id = params.wecom.bot_id;
          }
          return state.integrations;
        case 'planning.save':
          state.planning = params.planning;
          bumpRev();
          return { revision: state.revision, planning: state.planning };
        case 'profile.save': {
          const prof = params.profile;
          const idx = state.profiles.findIndex((x) => x.name === (params.originalName || prof.name));
          const row = {
            id: prof.name,
            name: prof.name,
            characterName: prof.character || '',
            emulatorName: prof.emulator || 'serial',
            savedAuthPath: idx >= 0 ? state.profiles[idx].savedAuthPath : null,
            enabled: !!prof.enabled,
            client: prof.client || 'Official',
            schemes: prof.schemes || [],
            configuration: prof,
            lastLogin: idx >= 0 ? state.profiles[idx].lastLogin : null,
            lastResult: idx >= 0 ? state.profiles[idx].lastResult : null,
            runs: idx >= 0 ? state.profiles[idx].runs : [],
          };
          if (idx >= 0) state.profiles[idx] = row;
          else state.profiles.push(row);
          bumpRev();
          return { revision: state.revision, profiles: state.profiles };
        }
        case 'profile.delete':
          state.profiles = state.profiles.filter((x) => x.name !== params.name);
          bumpRev();
          return { revision: state.revision, profiles: state.profiles };
        case 'settings.save':
          state.settings.configuration = params.settings;
          bumpRev();
          return { revision: state.revision };
        case 'account.authenticate':
          return { profile: params.profile, auth_path: `C:\\Planner\\auth\\${params.profile}.json` };
        case 'account.reveal_log':
          return { opened: true };
        default:
          throw new Error(`预览模式未模拟方法：${method}`);
      }
    };
  }

  let previewHandler = null;

  async function call(method, params = {}) {
    if (isPreview()) {
      if (!previewHandler) previewHandler = createPreviewBackend();
      return previewHandler(method, params);
    }
    const res = await fetch('api/rpc', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({
        request_id: makeId('req'),
        method,
        params,
      }),
    });
    let payload;
    try {
      payload = await res.json();
    } catch (_) {
      throw new Error(`HTTP ${res.status}`);
    }
    if (!payload || payload.ok !== true) {
      const err = (payload && payload.error) || {};
      const msg = err.message || `请求失败 (${res.status})`;
      const e = new Error(msg);
      e.code = err.code || 'unknown';
      throw e;
    }
    return payload.result;
  }

  function subscribeLogs(onChange, onStatus) {
    if (isPreview()) {
      if (onStatus) onStatus('preview');
      return () => {};
    }
    let es = null;
    let timer = null;
    let closed = false;

    const connect = () => {
      if (closed) return;
      try {
        es = new EventSource('api/log-events');
      } catch (_) {
        if (onStatus) onStatus('offline');
        return;
      }
      es.onopen = () => {
        if (onStatus) onStatus('live');
      };
      es.addEventListener('logs', () => {
        if (onChange) onChange();
      });
      es.onerror = () => {
        if (onStatus) onStatus('reconnecting');
        if (es) es.close();
        es = null;
        if (!closed) {
          timer = window.setTimeout(connect, 3000);
        }
      };
    };
    connect();

    return () => {
      closed = true;
      if (timer) window.clearTimeout(timer);
      if (es) es.close();
    };
  }

  window.PlannerRpc = {
    isPreview,
    makeId,
    call,
    subscribeLogs,
  };
})();
