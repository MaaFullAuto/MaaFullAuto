(() => {
  'use strict';

  const {
    el,
    clear,
    icon,
    toast,
    openDrawer,
    closeDrawer,
    openModal,
    closeModal,
    confirmDialog,
    taskPicker,
    policyEditor,
  } = window.PlannerUI;
  const { deepClone, taskShort, fmtTime } = window.PlannerSchema;
  const { call } = window.PlannerRpc;

  function openAuthModal(profileName, isExisting, onDone) {
    let phone = '';
    let password = '';

    const submit = async () => {
      if (!phone.trim() || !password) {
        toast('请输入森空岛手机号与密码', 'err');
        return;
      }
      try {
        const res = await call('account.authenticate', {
          profile: profileName,
          phone: phone.trim(),
          password,
          existing: Boolean(isExisting),
        });
        closeModal();
        toast(`森空岛认证成功：${profileName}`, 'ok');
        await onDone(res && (res.auth_path || res.savedAuthPath) ? res.auth_path || res.savedAuthPath : null);
      } catch (err) {
        toast(`认证失败：${err.message}`, 'err');
      }
    };

    const body = el(
      'div',
      { class: 'list' },
      el('div', {
        class: 'card-sub',
        text: '密码仅用于向森空岛换取本地凭据，不会写入日志或配置文件。',
      }),
      el(
        'div',
        { class: 'field' },
        el('label', { class: 'field-label', text: '手机号' }),
        el('input', {
          class: 'input mono',
          type: 'text',
          autocomplete: 'off',
          onInput: (ev) => {
            phone = ev.target.value;
          },
        }),
      ),
      el(
        'div',
        { class: 'field' },
        el('label', { class: 'field-label', text: '密码' }),
        el('input', {
          class: 'input',
          type: 'password',
          autocomplete: 'off',
          onInput: (ev) => {
            password = ev.target.value;
          },
        }),
      ),
    );

    openModal({
      title: `森空岛登录认证 · ${profileName}`,
      body,
      footer: [
        el('button', { class: 'btn', type: 'button', onClick: closeModal }, '取消'),
        el('button', { class: 'btn primary', type: 'button', onClick: submit }, '开始认证'),
      ],
    });
  }

  function renderAccounts(appState) {
    const summary = appState.summary || {};
    const profiles = summary.profiles || [];
    const orphans = summary.orphanProfiles || [];
    const globalDefaults =
      (summary.settings && summary.settings.configuration) || summary.policyDefaults || {};

    if (!appState.selectedAccount || (!appState.accountCreating && !profiles.some((p) => p.name === appState.selectedAccount))) {
      appState.selectedAccount = profiles[0] ? profiles[0].name : null;
      appState.accountDraft = null;
      appState.accountDirty = false;
    }

    const loadDraft = (prof) => {
      appState.accountDraft = deepClone(prof.configuration || {
        name: prof.name,
        enabled: prof.enabled,
        character: prof.characterName || undefined,
        emulator: prof.emulatorName || undefined,
        client: prof.client || 'Official',
        schemes: prof.schemes || [],
      });
      if (!Array.isArray(appState.accountDraft.schemes)) appState.accountDraft.schemes = [];
      appState.accountOrigName = prof.name;
      appState.accountCopyFrom = null;
      appState.accountCreating = false;
      appState.accountSchemeRenames = {};
      appState.accountSavedAuthPath = null;
      appState.accountDirty = false;
    };

    if (!appState.accountCreating && appState.selectedAccount && !appState.accountDraft) {
      const prof = profiles.find((p) => p.name === appState.selectedAccount);
      if (prof) loadDraft(prof);
    }

    const markDirty = () => {
      appState.accountDirty = true;
      appState.render();
    };

    const startCreate = (copyFromProf = null) => {
      appState.accountCreating = true;
      appState.selectedAccount = null;
      appState.accountOrigName = null;
      appState.accountCopyFrom = copyFromProf ? copyFromProf.name : null;
      appState.accountSchemeRenames = {};
      appState.accountSavedAuthPath = null;
      appState.accountDraft = copyFromProf
        ? { ...deepClone(copyFromProf.configuration), name: `${copyFromProf.name}-copy` }
        : {
            name: '',
            enabled: true,
            client: 'Official',
            schemes: [
              { id: 'complete', tasks: ['infrast', 'fight', 'recruit', 'credit', 'rewards'] },
              { id: 'partial', tasks: ['infrast'] },
            ],
          };
      appState.accountDirty = true;
      appState.accountTab = 'profile';
      appState.render();
    };

    const saveAccount = async () => {
      const draft = appState.accountDraft;
      if (!draft || !draft.name || !draft.name.trim()) {
        toast('请填写账号名称', 'err');
        return;
      }
      draft.name = draft.name.trim();
      const cleaned = deepClone(draft);
      if (!cleaned.character) delete cleaned.character;
      if (!cleaned.emulator) delete cleaned.emulator;

      try {
        const params = {
          expected_revision: summary.revision,
          originalName: appState.accountCreating ? null : appState.accountOrigName,
          copyFrom: appState.accountCreating ? appState.accountCopyFrom : null,
          profile: cleaned,
          savedAuthPath: appState.accountSavedAuthPath,
          detach_removed_schemes: true,
        };
        if (!appState.accountCreating && Object.keys(appState.accountSchemeRenames || {}).length > 0) {
          params.scheme_renames = appState.accountSchemeRenames;
        }
        await call('profile.save', params);
        appState.selectedAccount = cleaned.name;
        appState.accountCreating = false;
        appState.accountDraft = null;
        appState.accountDirty = false;
        appState.accountSchemeRenames = {};
        toast(`账号「${cleaned.name}」已保存`, 'ok');
        await appState.refreshAll();
      } catch (err) {
        toast(`保存失败：${err.message}`, 'err');
      }
    };

    const layout = el('div', { class: 'master-detail' });

    // Left rail: Account List
    const leftCard = el(
      'div',
      { class: 'card' },
      el(
        'div',
        { class: 'card-head' },
        el('h3', { class: 'card-title', text: `账号 (${profiles.length})` }),
        el(
          'button',
          { class: 'btn primary xs', type: 'button', onClick: () => startCreate(null) },
          icon('plus', 12),
          '新建',
        ),
      ),
    );

    const accList = el('div', { class: 'list' });
    profiles.forEach((prof) => {
      const active = !appState.accountCreating && appState.selectedAccount === prof.name;
      accList.appendChild(
        el(
          'button',
          {
            type: 'button',
            class: `account-nav-item ${active ? 'active' : ''}`,
            onClick: () => {
              appState.selectedAccount = prof.name;
              loadDraft(prof);
              appState.accountHistory = null;
              appState.render();
              if (appState.accountTab === 'policy') {
                appState.loadAccountHistory(prof.name);
              }
            },
          },
          el(
            'div',
            null,
            el('div', { class: 'fw-600', text: prof.name }),
            el('div', { class: 'card-sub mono', text: prof.characterName || prof.emulatorName || '未绑定' }),
          ),
          el('span', { class: `dot ${prof.enabled ? (prof.savedAuthPath ? 'ok' : 'warn') : ''}` }),
        ),
      );
    });
    leftCard.appendChild(accList);

    if (orphans.length > 0) {
      leftCard.appendChild(el('div', { class: 'divider' }));
      leftCard.appendChild(el('div', { class: 'field-label', text: '孤儿状态数据' }));
      orphans.forEach((name) => {
        leftCard.appendChild(
          el(
            'div',
            { class: 'list-item' },
            el('span', { class: 'mono', text: name }),
            el(
              'button',
              {
                class: 'btn danger xs',
                type: 'button',
                onClick: async () => {
                  const ok = await confirmDialog({
                    title: `清理孤儿状态 · ${name}`,
                    message: '将移除已删除账号残留的 SQLite 历史与状态事实，不影响现有账号。',
                    confirmText: '清理',
                    danger: true,
                  });
                  if (!ok) return;
                  try {
                    await call('profile.delete', {
                      name,
                      orphanOnly: true,
                      expected_revision: summary.revision,
                    });
                    toast(`已清理孤儿状态：${name}`, 'ok');
                    await appState.refreshAll();
                  } catch (err) {
                    toast(err.message, 'err');
                  }
                },
              },
              '清理',
            ),
          ),
        );
      });
    }

    layout.appendChild(leftCard);

    // Right pane: Account Detail
    const right = el('div', { class: 'list' });
    const draft = appState.accountDraft;
    const currentProf = profiles.find((p) => p.name === appState.selectedAccount) || null;

    if (!draft) {
      right.appendChild(el('div', { class: 'empty', text: '请选择左侧账号，或点击「新建」添加账号。' }));
      layout.appendChild(right);
      return layout;
    }

    const tab = appState.accountTab || 'profile';
    right.appendChild(
      el(
        'div',
        { class: 'card-head' },
        el(
          'div',
          { class: 'tabs' },
          [
            ['profile', '档案与认证'],
            ['schemes', `任务方案 (${(draft.schemes || []).length})`],
            ['policy', '策略与历史'],
          ].map(([id, label]) =>
            el(
              'button',
              {
                type: 'button',
                class: `tab ${tab === id ? 'active' : ''}`,
                onClick: () => {
                  appState.accountTab = id;
                  appState.render();
                  if (id === 'policy' && currentProf && !appState.accountHistory) {
                    appState.loadAccountHistory(currentProf.name);
                  }
                },
              },
              label,
            ),
          ),
        ),
        !appState.accountCreating && currentProf
          ? el(
              'div',
              { class: 'btn-group' },
              el('button', { class: 'btn sm', type: 'button', onClick: () => startCreate(currentProf) }, '克隆账号'),
              el(
                'button',
                {
                  class: 'btn danger sm',
                  type: 'button',
                  onClick: async () => {
                    const ok = await confirmDialog({
                      title: `删除账号 ${currentProf.name}`,
                      message: '将移除账号 TOML 配置、认证文件及排期中的引用。此操作不可撤销。',
                      confirmText: '确认删除',
                      danger: true,
                    });
                    if (!ok) return;
                    try {
                      await call('profile.delete', {
                        name: currentProf.name,
                        expected_revision: summary.revision,
                      });
                      appState.selectedAccount = null;
                      appState.accountDraft = null;
                      appState.accountDirty = false;
                      toast(`已删除账号：${currentProf.name}`, 'ok');
                      await appState.refreshAll();
                    } catch (err) {
                      toast(err.message, 'err');
                    }
                  },
                },
                '删除账号',
              ),
            )
          : null,
      ),
    );

    if (tab === 'profile') {
      right.appendChild(
        el(
          'div',
          { class: 'card' },
          el('h3', { class: 'card-title', text: appState.accountCreating ? '新建账号档案' : `基本档案 · ${draft.name}` }),
          el('div', { class: 'divider' }),
          el(
            'div',
            { class: 'form-grid' },
            el(
              'div',
              { class: 'field' },
              el('label', { class: 'field-label', text: '账号标识（文件名）' }),
              el('input', {
                class: 'input mono',
                value: draft.name || '',
                placeholder: '例如 alpha',
                onInput: (ev) => {
                  draft.name = ev.target.value;
                  appState.accountDirty = true;
                },
              }),
            ),
            el(
              'div',
              { class: 'field' },
              el('label', { class: 'field-label', text: '森空岛角色名（可选）' }),
              el('input', {
                class: 'input',
                value: draft.character || '',
                placeholder: '例如 玛嘉烈#5715',
                onInput: (ev) => {
                  draft.character = ev.target.value.trim() || undefined;
                  appState.accountDirty = true;
                },
              }),
            ),
            el(
              'div',
              { class: 'field' },
              el('label', { class: 'field-label', text: '客户端类型' }),
              el(
                'select',
                {
                  class: 'select',
                  value: draft.client || 'Official',
                  onChange: (ev) => {
                    draft.client = ev.target.value;
                    markDirty();
                  },
                },
                el('option', { value: 'Official', selected: (draft.client || 'Official') === 'Official', text: '官服（Official）' }),
                el('option', { value: 'Bilibili', selected: draft.client === 'Bilibili', text: 'B 服（Bilibili）' }),
              ),
            ),
            el(
              'div',
              { class: 'field' },
              el('label', { class: 'field-label', text: '默认模拟器（排期可覆盖）' }),
              el('input', {
                class: 'input mono',
                value: draft.emulator || '',
                placeholder: '留空使用排期绑定模拟器',
                onInput: (ev) => {
                  draft.emulator = ev.target.value.trim() || undefined;
                  appState.accountDirty = true;
                },
              }),
            ),
          ),
          el('div', { class: 'divider' }),
          el(
            'div',
            { class: 'kv-row' },
            el(
              'label',
              { class: 'toggle' },
              el('input', {
                type: 'checkbox',
                checked: Boolean(draft.enabled),
                onChange: (ev) => {
                  draft.enabled = ev.target.checked;
                  markDirty();
                },
              }),
              el('span', { text: '启用此账号' }),
            ),
            el(
              'div',
              { class: 'btn-group' },
              el('span', {
                class: `badge ${currentProf && currentProf.savedAuthPath ? 'ok' : 'warn'}`,
                text: currentProf && currentProf.savedAuthPath ? '森空岛凭据已保存' : '尚未认证森空岛',
              }),
              el(
                'button',
                {
                  class: 'btn sm',
                  type: 'button',
                  disabled: !draft.name || !draft.name.trim(),
                  onClick: () =>
                    openAuthModal(draft.name.trim(), !appState.accountCreating, async (savedPath) => {
                      appState.accountSavedAuthPath = savedPath;
                      await appState.refreshAll();
                    }),
                },
                '森空岛登录认证',
              ),
            ),
          ),
        ),
      );
    } else if (tab === 'schemes') {
      const openSchemeDrawer = (existing, idx) => {
        const isNew = idx == null;
        const origId = existing ? existing.id : null;
        const item = existing ? deepClone(existing) : { id: '', tasks: ['infrast', 'fight', 'recruit', 'credit', 'rewards'] };
        const mergedAccountDefaults = { ...deepClone(globalDefaults), ...deepClone(draft) };
        delete mergedAccountDefaults.schemes;

        const body = el('div', { class: 'list' });
        body.appendChild(
          el(
            'div',
            { class: 'field' },
            el('label', { class: 'field-label', text: '方案 ID' }),
            el('input', {
              class: 'input mono',
              value: item.id,
              placeholder: '例如 complete / partial / event-clear',
              onInput: (ev) => {
                item.id = ev.target.value.trim();
              },
            }),
          ),
        );
        body.appendChild(
          taskPicker(item.tasks || [], (next) => {
            item.tasks = next;
          }),
        );
        body.appendChild(el('div', { class: 'divider' }));
        body.appendChild(el('div', { class: 'field-label', text: '方案级策略覆盖（留空则继承账号与全局策略）' }));
        body.appendChild(
          policyEditor({
            target: item,
            defaults: mergedAccountDefaults,
            scope: `scheme:${draft.name || 'new'}:${item.id || 'new'}`,
            openState: appState.openDetails,
            kvModes: appState.kvModes,
            onChange: () => {},
          }),
        );

        const apply = () => {
          if (!item.id) {
            toast('请填写方案 ID', 'err');
            return;
          }
          if (!item.tasks || item.tasks.length === 0) {
            toast('请至少选择一个任务', 'err');
            return;
          }
          if (!isNew && origId && origId !== item.id) {
            appState.accountSchemeRenames[origId] = item.id;
          }
          if (isNew) draft.schemes.push(item);
          else draft.schemes[idx] = item;
          closeDrawer();
          markDirty();
        };

        openDrawer({
          title: isNew ? '新建任务方案' : `编辑方案 · ${origId}`,
          subtitle: '日常与按需专项（推关/保全/卫戍）均可自由组合',
          body,
          footer: [
            el('button', { class: 'btn', type: 'button', onClick: closeDrawer }, '取消'),
            el('button', { class: 'btn primary', type: 'button', onClick: apply }, '应用到账号草稿'),
          ],
        });
      };

      right.appendChild(
        el(
          'div',
          { class: 'section-bar' },
          el('h3', { class: 'section-title', text: '账号任务方案' }),
          el(
            'button',
            { class: 'btn primary sm', type: 'button', onClick: () => openSchemeDrawer(null, null) },
            icon('plus', 13),
            '新建方案',
          ),
        ),
      );

      if ((draft.schemes || []).length === 0) {
        right.appendChild(el('div', { class: 'empty', text: '暂无方案，点击「新建方案」开始编排任务。' }));
      } else {
        const grid = el('div', { class: 'grid-2' });
        draft.schemes.forEach((s, idx) => {
          const overrideKeys = Object.keys(s).filter((k) => k !== 'id' && k !== 'tasks');
          grid.appendChild(
            el(
              'div',
              { class: 'card' },
              el(
                'div',
                { class: 'card-head' },
                el(
                  'h4',
                  { class: 'card-title' },
                  s.id,
                  overrideKeys.length > 0
                    ? el('span', { class: 'badge accent', text: `${overrideKeys.length} 组策略覆盖` })
                    : null,
                ),
                el(
                  'div',
                  { class: 'btn-group' },
                  el('button', { class: 'btn sm', type: 'button', onClick: () => openSchemeDrawer(s, idx) }, '编辑'),
                  el(
                    'button',
                    {
                      class: 'btn danger sm',
                      type: 'button',
                      onClick: () => {
                        draft.schemes.splice(idx, 1);
                        markDirty();
                      },
                    },
                    '删除',
                  ),
                ),
              ),
              el(
                'div',
                { class: 'chips' },
                (s.tasks || []).map((t) =>
                  el('span', {
                    class: `badge ${['clearance', 'sss', 'stronghold_protocol'].includes(t) ? 'violet' : 'accent'}`,
                    text: taskShort(t),
                  }),
                ),
              ),
            ),
          );
        });
        right.appendChild(grid);
      }
    } else {
      // Policy & History tab
      right.appendChild(
        el(
          'div',
          { class: 'card' },
          el('div', { class: 'card-head' }, el('h3', { class: 'card-title', text: '账号级策略覆盖' }), el('span', { class: 'card-sub', text: '仅需填写与全局不同的项' })),
          policyEditor({
            target: draft,
            defaults: globalDefaults,
            scope: `account:${draft.name || 'new'}`,
            openState: appState.openDetails,
            kvModes: appState.kvModes,
            onChange: () => {
              appState.accountDirty = true;
              appState.render();
            },
          }),
        ),
      );

      if (currentProf) {
        const hist = appState.accountHistory;
        const histCard = el(
          'div',
          { class: 'card' },
          el(
            'div',
            { class: 'card-head' },
            el('h3', { class: 'card-title', text: '最近执行历史' }),
            el(
              'button',
              {
                class: 'btn sm',
                type: 'button',
                onClick: () => appState.loadAccountHistory(currentProf.name),
              },
              icon('refresh', 13),
              '刷新历史',
            ),
          ),
        );
        if (!hist) {
          histCard.appendChild(el('div', { class: 'empty', text: '正在加载执行历史…' }));
        } else if (!hist.history || hist.history.length === 0) {
          histCard.appendChild(el('div', { class: 'empty', text: '暂无历史记录' }));
        } else {
          histCard.appendChild(
            el(
              'div',
              { class: 'list' },
              hist.history.slice(0, 20).map((row, idx) => {
                const file = (hist.logFiles || [])[idx];
                return el(
                  'div',
                  { class: 'list-item' },
                  el(
                    'div',
                    null,
                    el(
                      'div',
                      { class: 'chips' },
                      el('span', {
                        class: `badge ${row.result === 'succeeded' ? 'ok' : row.result === 'failed' ? 'err' : 'warn'}`,
                        text: row.result || 'unknown',
                      }),
                      el('span', { class: 'mono card-sub', text: fmtTime(row.time) }),
                    ),
                    el('div', { class: 'card-sub mono', text: row.detail || '' }),
                  ),
                  file
                    ? el(
                        'button',
                        {
                          class: 'btn xs',
                          type: 'button',
                          onClick: async () => {
                            try {
                              await call('account.reveal_log', {
                                profile: currentProf.name,
                                path: file,
                                offset: 0,
                              });
                              toast('已在文件资源管理器定位日志文件', 'ok');
                            } catch (err) {
                              toast(err.message, 'err');
                            }
                          },
                        },
                        '打开日志目录',
                      )
                    : null,
                );
              }),
            ),
          );
        }
        right.appendChild(histCard);
      }
    }

    if (appState.accountDirty) {
      right.appendChild(
        el(
          'div',
          { class: 'dirty-bar' },
          el('span', {
            text: appState.accountCreating
              ? '新建账号尚未保存'
              : `账号「${draft.name}」有未保存的改动`,
          }),
          el(
            'div',
            { class: 'btn-group' },
            el(
              'button',
              {
                class: 'btn',
                type: 'button',
                onClick: () => {
                  appState.accountDraft = null;
                  appState.accountCreating = false;
                  appState.accountDirty = false;
                  appState.render();
                },
              },
              '放弃改动',
            ),
            el('button', { class: 'btn primary', type: 'button', onClick: saveAccount }, '保存账号'),
          ),
        ),
      );
    }

    layout.appendChild(right);
    return layout;
  }

  window.PlannerViewsAccounts = { renderAccounts };
})();
