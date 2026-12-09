(() => {
  'use strict';

  const { el, clear, icon, toast, policyEditor, tagListInput } = window.PlannerUI;
  const { deepClone, fmtTime } = window.PlannerSchema;
  const { call } = window.PlannerRpc;

  function renderLogEntriesNode(appState) {
    const curLevel = appState.logLevel || '';
    const curQuery = appState.logQuery || '';
    const entries = (appState.logs || []).filter((entry) => {
      if (curLevel && String(entry.level || '').toLowerCase() !== curLevel) return false;
      if (curQuery) {
        const hay = `${entry.channel || ''} ${entry.stage || ''} ${entry.message || ''}`.toLowerCase();
        if (!hay.includes(curQuery.toLowerCase())) return false;
      }
      return true;
    });
    const host = el('div', { class: 'log-stream-host' });
    host.appendChild(
      entries.length === 0
        ? el('div', { class: 'empty', text: '当前筛选条件下暂无日志' })
        : el(
            'div',
            { class: 'log-console' },
            entries.map((entry) =>
              el(
                'div',
                { class: 'log-line' },
                el('span', { class: 'log-time', text: fmtTime(entry.timestamp) }),
                el('span', { class: `log-lvl ${String(entry.level || 'info').toLowerCase()}`, text: entry.level || 'info' }),
                el('span', { class: 'log-ch', text: entry.channel || 'daemon' }),
                el('span', { class: 'log-msg', text: entry.message || '' }),
              ),
            ),
          ),
    );
    if (appState.logsHasMore) {
      host.appendChild(
        el(
          'div',
          { class: 'center-bar' },
          el(
            'button',
            { class: 'btn sm', type: 'button', onClick: () => appState.loadLogs(true) },
            '加载更早日志',
          ),
        ),
      );
    }
    return host;
  }

  function patchLogStream(appState) {
    const existing = document.querySelector('.log-stream-host');
    if (!existing || !existing.parentNode) return false;
    const prevConsole = existing.querySelector('.log-console');
    const prevScrollTop = prevConsole ? prevConsole.scrollTop : 0;
    const next = renderLogEntriesNode(appState);
    existing.parentNode.replaceChild(next, existing);
    const nextConsole = next.querySelector('.log-console');
    if (nextConsole && prevScrollTop > 0) nextConsole.scrollTop = prevScrollTop;
    return true;
  }

  function renderSystem(appState) {
    const root = el('div', { class: 'list' });
    const tab = appState.systemTab || 'logs';
    const summary = appState.summary || {};
    const profiles = summary.profiles || [];

    root.appendChild(
      el(
        'div',
        { class: 'tabs' },
        [
          ['logs', '实时日志与告警'],
          ['settings', '运行与全局策略'],
          ['startup', '自启动与通知'],
        ].map(([id, label]) =>
          el(
            'button',
            {
              type: 'button',
              class: `tab ${tab === id ? 'active' : ''}`,
              onClick: () => {
                appState.systemTab = id;
                appState.render();
                if (id === 'startup') appState.loadSystemExtras();
              },
            },
            label,
          ),
        ),
      ),
    );

    if (tab === 'logs') {
      const channels = [
        { id: '', label: '全部频道' },
        { id: 'daemon', label: 'daemon' },
        ...profiles.map((p) => ({ id: `profile:${p.name}`, label: p.name })),
      ];
      const curChannel = appState.logChannel || '';
      const curLevel = appState.logLevel || '';
      const curQuery = appState.logQuery || '';

      const toolbar = el(
        'div',
        { class: 'card' },
        el(
          'div',
          { class: 'card-head' },
          el(
            'div',
            { class: 'chips' },
            channels.map((ch) =>
              el(
                'button',
                {
                  type: 'button',
                  class: `btn xs ${curChannel === ch.id ? 'primary' : ''}`,
                  onClick: () => {
                    appState.logChannel = ch.id;
                    appState.loadLogs(false);
                  },
                },
                ch.label,
              ),
            ),
          ),
          el(
            'div',
            { class: 'btn-group' },
            el(
              'select',
              {
                class: 'select',
                value: curLevel,
                onChange: (ev) => {
                  appState.logLevel = ev.target.value;
                  patchLogStream(appState);
                },
              },
              el('option', { value: '', selected: curLevel === '', text: '全部级别' }),
              el('option', { value: 'info', selected: curLevel === 'info', text: 'INFO' }),
              el('option', { value: 'warn', selected: curLevel === 'warn', text: 'WARN' }),
              el('option', { value: 'error', selected: curLevel === 'error', text: 'ERROR' }),
            ),
            el('input', {
              class: 'input',
              type: 'search',
              placeholder: '筛选关键词…',
              value: curQuery,
              onInput: (ev) => {
                appState.logQuery = ev.target.value;
                patchLogStream(appState);
              },
            }),
            el(
              'button',
              { class: 'btn sm', type: 'button', onClick: () => appState.loadLogs(false) },
              icon('refresh', 13),
              '刷新',
            ),
          ),
        ),
        renderLogEntriesNode(appState),
      );
      root.appendChild(toolbar);
      return root;
    }

    if (tab === 'settings') {
      const rev = summary.revision || null;
      if (!appState.settingsDraft || (!appState.settingsDirty && appState.settingsDraftRev !== rev)) {
        appState.settingsDraft = deepClone((summary.settings && summary.settings.configuration) || {});
        appState.settingsDraftRev = rev;
        appState.settingsDirty = false;
      }
      const cfg = appState.settingsDraft;
      if (!cfg.advanced || typeof cfg.advanced !== 'object') cfg.advanced = {};
      if (!cfg.retention || typeof cfg.retention !== 'object') {
        cfg.retention = { log_days: 7, history_days: 14, diagnostics_days: 7 };
      }

      let dirtyBar = null;
      const markDirty = () => {
        appState.settingsDirty = true;
        if (dirtyBar) dirtyBar.style.display = '';
      };

      const saveSettings = async () => {
        const cleaned = deepClone(cfg);
        if (cleaned.advanced) {
          for (const k of ['resource_directory', 'adb', 'graph_overrides']) {
            if (!cleaned.advanced[k]) delete cleaned.advanced[k];
          }
          delete cleaned.advanced.core_library;
          if (Object.keys(cleaned.advanced).length === 0) delete cleaned.advanced;
        }
        if (!cleaned.mumu) delete cleaned.mumu;
        try {
          await call('settings.save', {
            expected_revision: summary.revision,
            settings: cleaned,
          });
          appState.settingsDraft = null;
          appState.settingsDirty = false;
          toast('全局设置已保存并立即生效', 'ok');
          await appState.refreshAll();
        } catch (err) {
          toast(`保存失败：${err.message}`, 'err');
        }
      };

      root.appendChild(
        el(
          'div',
          { class: 'card' },
          el('h3', { class: 'card-title', text: '基础路径与运行参数' }),
          el('div', { class: 'divider' }),
          el(
            'div',
            { class: 'form-grid' },
            el(
              'div',
              { class: 'field' },
              el('label', { class: 'field-label', text: 'MuMu 安装目录' }),
              el('input', {
                class: 'input mono',
                value: cfg.mumu || '',
                onInput: (ev) => {
                  cfg.mumu = ev.target.value.trim();
                  appState.settingsDirty = true;
                },
              }),
            ),
            el(
              'div',
              { class: 'field' },
              el('label', { class: 'field-label', text: '运行资产目录（runtime_directory）' }),
              el('input', {
                class: 'input mono',
                value: cfg.runtime_directory || '',
                onInput: (ev) => {
                  cfg.runtime_directory = ev.target.value.trim();
                  appState.settingsDirty = true;
                },
              }),
            ),
            el(
              'div',
              { class: 'field' },
              el('label', { class: 'field-label', text: '森空岛认证目录（auth_directory）' }),
              el('input', {
                class: 'input mono',
                value: cfg.auth_directory || '',
                onInput: (ev) => {
                  cfg.auth_directory = ev.target.value.trim();
                  appState.settingsDirty = true;
                },
              }),
            ),
            el(
              'div',
              { class: 'field' },
              el('label', { class: 'field-label', text: '每日维护时间（HH:MM）' }),
              el('input', {
                class: 'input mono',
                value: cfg.maintenance_time || '11:00',
                onInput: (ev) => {
                  cfg.maintenance_time = ev.target.value.trim();
                  appState.settingsDirty = true;
                },
              }),
            ),
            el(
              'div',
              { class: 'field' },
              el('label', { class: 'field-label', text: '单次执行超时（秒）' }),
              el('input', {
                class: 'input mono',
                type: 'number',
                value: String(cfg.execution_timeout ?? 7200),
                onInput: (ev) => {
                  cfg.execution_timeout = Number(ev.target.value) || 7200;
                  appState.settingsDirty = true;
                },
              }),
            ),
            el(
              'div',
              { class: 'field' },
              el('label', { class: 'field-label', text: '触控模式（touch_mode）' }),
              el('input', {
                class: 'input mono',
                value: cfg.touch_mode || 'MiniTouch',
                onInput: (ev) => {
                  cfg.touch_mode = ev.target.value.trim();
                  appState.settingsDirty = true;
                },
              }),
            ),
            el(
              'div',
              { class: 'field' },
              el('label', { class: 'field-label', text: 'MaaCore 更新模式（core_mode）' }),
              el(
                'select',
                {
                  class: 'input',
                  onChange: (ev) => {
                    cfg.core_mode = ev.target.value;
                    appState.settingsDirty = true;
                  },
                },
                el('option', {
                  value: 'patched',
                  text: 'Patched（推荐，自动更新补丁版 Core）',
                  selected: (cfg.core_mode || 'patched') === 'patched',
                }),
                el('option', {
                  value: 'official',
                  text: 'Official（官方原版 Core）',
                  selected: cfg.core_mode === 'official',
                }),
              ),
            ),
          ),
          el('div', { class: 'divider' }),
          el(
            'div',
            { class: 'chips' },
            el(
              'label',
              { class: 'toggle' },
              el('input', {
                type: 'checkbox',
                checked: Boolean(cfg.maintenance),
                onChange: (ev) => {
                  cfg.maintenance = ev.target.checked;
                  markDirty();
                },
              }),
              el('span', { text: '自动更新维护' }),
            ),
            el(
              'label',
              { class: 'toggle' },
              el('input', {
                type: 'checkbox',
                checked: Boolean(cfg.cleanup),
                onChange: (ev) => {
                  cfg.cleanup = ev.target.checked;
                  markDirty();
                },
              }),
              el('span', { text: '自动清理旧缓存与状态库' }),
            ),
            el(
              'label',
              { class: 'toggle' },
              el('input', {
                type: 'checkbox',
                checked: Boolean(cfg.web_trust_loopback_proxy),
                onChange: (ev) => {
                  cfg.web_trust_loopback_proxy = ev.target.checked;
                  markDirty();
                },
              }),
              el('span', { text: '信任本机反向代理' }),
            ),
          ),
        ),
      );

      // Retention policy ([retention])
      root.appendChild(
        el(
          'div',
          { class: 'card' },
          el(
            'div',
            { class: 'card-head' },
            el('h3', { class: 'card-title', text: '数据保留与自动清理（[retention]）' }),
            el('span', {
              class: 'card-sub',
              text: '成功任务立即清理临时 work 目录，失败现场归档至可读 diagnostics 目录，过期活动台账自动回收',
            }),
          ),
          el(
            'div',
            { class: 'form-grid' },
            el(
              'div',
              { class: 'field' },
              el('label', { class: 'field-label', text: '日志与事件保留天数（log_days）' }),
              el('input', {
                class: 'input mono',
                type: 'number',
                min: '1',
                max: '3650',
                value: String(cfg.retention.log_days ?? 7),
                onInput: (ev) => {
                  const v = Number(ev.target.value);
                  if (Number.isFinite(v) && v >= 1) cfg.retention.log_days = Math.floor(v);
                  appState.settingsDirty = true;
                },
              }),
            ),
            el(
              'div',
              { class: 'field' },
              el('label', { class: 'field-label', text: '归档执行记录保留天数（history_days）' }),
              el('input', {
                class: 'input mono',
                type: 'number',
                min: '1',
                max: '3650',
                value: String(cfg.retention.history_days ?? 14),
                onInput: (ev) => {
                  const v = Number(ev.target.value);
                  if (Number.isFinite(v) && v >= 1) cfg.retention.history_days = Math.floor(v);
                  appState.settingsDirty = true;
                },
              }),
            ),
            el(
              'div',
              { class: 'field' },
              el('label', { class: 'field-label', text: '失败诊断现场保留天数（diagnostics_days）' }),
              el('input', {
                class: 'input mono',
                type: 'number',
                min: '0',
                max: '3650',
                value: String(cfg.retention.diagnostics_days ?? 7),
                onInput: (ev) => {
                  const v = Number(ev.target.value);
                  if (Number.isFinite(v) && v >= 0) cfg.retention.diagnostics_days = Math.floor(v);
                  appState.settingsDirty = true;
                },
              }),
              el('span', { class: 'field-hint', text: '填 0 表示失败后也不在磁盘保留诊断文件' }),
            ),
          ),
        ),
      );

      // Advanced (Patched Core + Hot-fix Graph Overrides!)
      root.appendChild(
        el(
          'div',
          { class: 'card' },
          el(
            'div',
            { class: 'card-head' },
            el('h3', { class: 'card-title', text: '高级运行配置（[advanced]）' }),
            el('span', { class: 'card-sub', text: '私有任务图热覆盖目录与自定义外部依赖路径' }),
          ),
          el(
            'div',
            { class: 'form-grid' },
            el(
              'div',
              { class: 'field' },
              el('label', { class: 'field-label', text: '任务图外置覆盖目录（graph_overrides）' }),
              el('input', {
                class: 'input mono',
                value: cfg.advanced.graph_overrides || '',
                placeholder: '绝对目录路径，放置同名 JSON 即可热修界面漂移',
                onInput: (ev) => {
                  cfg.advanced.graph_overrides = ev.target.value.trim();
                  appState.settingsDirty = true;
                },
              }),
            ),
            el(
              'div',
              { class: 'field' },
              el('label', { class: 'field-label', text: '自定义资源目录（可选，留空走官方热更）' }),
              el('input', {
                class: 'input mono',
                value: cfg.advanced.resource_directory || '',
                onInput: (ev) => {
                  cfg.advanced.resource_directory = ev.target.value.trim();
                  appState.settingsDirty = true;
                },
              }),
            ),
            el(
              'div',
              { class: 'field' },
              el('label', { class: 'field-label', text: '自定义 ADB 路径（可选）' }),
              el('input', {
                class: 'input mono',
                value: cfg.advanced.adb || '',
                onInput: (ev) => {
                  cfg.advanced.adb = ev.target.value.trim();
                  appState.settingsDirty = true;
                },
              }),
            ),
          ),
        ),
      );

      // Global Default Policy
      root.appendChild(
        el(
          'div',
          { class: 'card' },
          el(
            'div',
            { class: 'card-head' },
            el('h3', { class: 'card-title', text: '全局默认业务策略' }),
            el('span', { class: 'card-sub', text: '各账号与方案默认继承此处配置' }),
          ),
          policyEditor({
            target: cfg,
            defaults: summary.policyDefaults || {},
            scope: 'global',
            openState: appState.openDetails,
            kvModes: appState.kvModes,
            onChange: markDirty,
          }),
        ),
      );

      dirtyBar = el(
        'div',
        { class: 'dirty-bar', style: appState.settingsDirty ? '' : 'display:none' },
        el('span', { text: '系统设置有未保存的改动' }),
        el(
          'div',
          { class: 'btn-group' },
          el(
            'button',
            {
              class: 'btn',
              type: 'button',
              onClick: () => {
                appState.settingsDraft = null;
                appState.settingsDirty = false;
                appState.render();
              },
            },
            '放弃改动',
          ),
          el('button', { class: 'btn primary', type: 'button', onClick: saveSettings }, '保存设置'),
        ),
      );
      root.appendChild(dirtyBar);
      return root;
    }

    // Tab 3: Startup & Notification Integrations
    const startup = appState.startup;
    const integrations = appState.integrations;

    root.appendChild(
      el(
        'div',
        { class: 'card' },
        el('div', { class: 'card-head' }, el('h3', { class: 'card-title', text: '登录自启动（当前用户 HKCU Run）' })),
        startup
          ? el(
              'div',
              { class: 'kv-row' },
              el(
                'div',
                null,
                el('div', { text: '在当前 Windows 用户登录桌面后自动启动 MAA Full Auto 守护进程' }),
                el('div', { class: 'card-sub', text: '无需管理员权限或 Windows 服务托管，卸载时自动清理。' }),
              ),
              el(
                'label',
                { class: 'toggle' },
                el('input', {
                  type: 'checkbox',
                  checked: Boolean(startup.enabled),
                  onChange: async (ev) => {
                    try {
                      const res = await call('startup.set', { enabled: ev.target.checked });
                      appState.startup = res;
                      toast(res.enabled ? '已开启登录自启动' : '已关闭登录自启动', 'ok');
                      appState.render();
                    } catch (err) {
                      toast(err.message, 'err');
                      appState.render();
                    }
                  },
                }),
                el('span', { text: startup.enabled ? '已开启' : '未开启' }),
              ),
            )
          : el('div', { class: 'card-sub', text: '加载自启动状态中…' }),
      ),
    );

    if (integrations && integrations.error) {
      root.appendChild(el('div', { class: 'card' }, el('div', { class: 'card-sub', text: integrations.error })));
    } else if (integrations) {
      let scEnabled = Boolean(integrations.serverchan && integrations.serverchan.enabled);
      let newSendKey = '';
      let weEnabled = Boolean(integrations.wecom && integrations.wecom.enabled);
      let weBotId = (integrations.wecom && integrations.wecom.bot_id) || '';
      let weSecret = '';
      let weAdmins = Array.isArray(integrations.wecom && integrations.wecom.admins)
        ? [...integrations.wecom.admins]
        : [];

      const targets = (integrations.serverchan && integrations.serverchan.targets) || [];

      const saveServerChan = async (removeIdx = null) => {
        try {
          const edit = {
            enabled: scEnabled,
            add_send_keys: newSendKey.trim() ? [newSendKey.trim()] : [],
            remove_send_keys: removeIdx != null ? [removeIdx] : [],
          };
          const res = await call('integrations.save', {
            expected_revision: integrations.revision,
            serverchan: edit,
          });
          appState.integrations = res;
          toast('Server酱通知设置已更新', 'ok');
          appState.render();
        } catch (err) {
          toast(err.message, 'err');
        }
      };

      const saveWeCom = async () => {
        try {
          const edit = {
            enabled: weEnabled,
            bot_id: weBotId.trim(),
            admins: weAdmins.map((s) => String(s).trim()).filter(Boolean),
            routes: (integrations.wecom && integrations.wecom.routes) || {},
          };
          if (weSecret.trim()) edit.secret = weSecret.trim();
          const res = await call('integrations.save', {
            expected_revision: integrations.revision,
            wecom: edit,
          });
          appState.integrations = res;
          toast('企业微信通知设置已更新', 'ok');
          appState.render();
        } catch (err) {
          toast(err.message, 'err');
        }
      };

      root.appendChild(
        el(
          'div',
          { class: 'grid-2' },
          el(
            'div',
            { class: 'card' },
            el(
              'div',
              { class: 'card-head' },
              el('h3', { class: 'card-title', text: 'Server酱告警推送' }),
              el(
                'label',
                { class: 'toggle' },
                el('input', {
                  type: 'checkbox',
                  checked: scEnabled,
                  onChange: (ev) => {
                    scEnabled = ev.target.checked;
                  },
                }),
                el('span', { text: '启用' }),
              ),
            ),
            el(
              'div',
              { class: 'list' },
              targets.length === 0
                ? el('div', { class: 'card-sub', text: '尚未添加 SendKey' })
                : targets.map((t, idx) =>
                    el(
                      'div',
                      { class: 'list-item' },
                      el('span', { class: 'mono', text: `${t.mask} (${t.status || 'idle'})` }),
                      el(
                        'button',
                        { class: 'btn danger xs', type: 'button', onClick: () => saveServerChan(idx) },
                        '删除',
                      ),
                    ),
                  ),
              el(
                'div',
                { class: 'field' },
                el('label', { class: 'field-label', text: '新增 SendKey' }),
                el('input', {
                  class: 'input mono',
                  type: 'password',
                  placeholder: 'SCT…',
                  onInput: (ev) => {
                    newSendKey = ev.target.value;
                  },
                }),
              ),
              el(
                'div',
                { class: 'btn-group' },
                el('button', { class: 'btn primary sm', type: 'button', onClick: () => saveServerChan(null) }, '保存 Server酱'),
              ),
            ),
          ),
          el(
            'div',
            { class: 'card' },
            el(
              'div',
              { class: 'card-head' },
              el('h3', { class: 'card-title', text: '企业微信机器人' }),
              el(
                'label',
                { class: 'toggle' },
                el('input', {
                  type: 'checkbox',
                  checked: weEnabled,
                  onChange: (ev) => {
                    weEnabled = ev.target.checked;
                  },
                }),
                el('span', { text: '启用' }),
              ),
            ),
            el(
              'div',
              { class: 'list' },
              el(
                'div',
                { class: 'field' },
                el('label', { class: 'field-label', text: 'Bot ID' }),
                el('input', {
                  class: 'input mono',
                  value: weBotId,
                  onInput: (ev) => {
                    weBotId = ev.target.value;
                  },
                }),
              ),
              el(
                'div',
                { class: 'field' },
                el('label', {
                  class: 'field-label',
                  text: integrations.wecom && integrations.wecom.secret_set ? 'Secret（已配置，留空保持不变）' : 'Secret',
                }),
                el('input', {
                  class: 'input mono',
                  type: 'password',
                  placeholder: '留空不修改',
                  onInput: (ev) => {
                    weSecret = ev.target.value;
                  },
                }),
              ),
              el(
                'div',
                { class: 'field' },
                el('label', { class: 'field-label', text: '管理员 ID（输入后按空格添加）' }),
                tagListInput({
                  values: weAdmins,
                  placeholder: '输入管理员 UserID 后按空格…',
                  onChange: (next) => {
                    weAdmins = next;
                  },
                }),
              ),
              el(
                'div',
                { class: 'btn-group' },
                el('button', { class: 'btn primary sm', type: 'button', onClick: saveWeCom }, '保存企业微信'),
              ),
            ),
          ),
        ),
      );
    }

    return root;
  }

  window.PlannerViewsSystem = { renderSystem, patchLogStream };
})();
