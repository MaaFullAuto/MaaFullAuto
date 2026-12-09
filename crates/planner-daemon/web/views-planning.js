(() => {
  'use strict';

  const { el, clear, icon, toast, openDrawer, closeDrawer, confirmDialog, tagListInput } = window.PlannerUI;
  const { WEEKDAYS, deepClone } = window.PlannerSchema;
  const { call, makeId } = window.PlannerRpc;

  function renderPlanning(appState) {
    const summary = appState.summary || {};
    const profiles = summary.profiles || [];
    const emulators = appState.emulators || [];
    const rev = summary.revision || null;
    if (!appState.planningDraft || (!appState.planningDirty && appState.planningDraftRev !== rev)) {
      appState.planningDraft = deepClone(summary.planning || { queues: [], schedules: [] });
      appState.planningDraftRev = rev;
      appState.planningRenames = {};
      appState.planningDirty = false;
    }

    const draft = appState.planningDraft;
    const container = el('div', { class: 'list' });

    const markDirty = () => {
      appState.planningDirty = true;
      appState.render();
    };

    const savePlanning = async () => {
      try {
        const params = {
          expected_revision: summary.revision,
          planning: draft,
        };
        if (Object.keys(appState.planningRenames || {}).length > 0) {
          params.schedule_renames = appState.planningRenames;
        }
        await call('planning.save', params);
        appState.planningDraft = null;
        appState.planningRenames = {};
        appState.planningDirty = false;
        toast('排期与队列已保存', 'ok');
        await appState.refreshAll();
      } catch (err) {
        toast(`保存失败：${err.message}`, 'err');
      }
    };

    const openScheduleDrawer = (existing, idx) => {
      const isNew = idx == null;
      const origId = existing ? existing.id : null;
      const item = existing
        ? deepClone(existing)
        : {
            id: '',
            emulator: (emulators[0] && emulators[0].name) || 'serial',
            queue: null,
            enabled: true,
            times: ['08:00'],
            weekdays: [1, 2, 3, 4, 5, 6, 7],
            members: [],
          };
      item.times = Array.isArray(item.times) ? [...item.times] : [];

      const body = el('div', { class: 'list' });

      const renderForm = () => {
        clear(body);
        body.appendChild(
          el(
            'div',
            { class: 'form-grid' },
            el(
              'div',
              { class: 'field' },
              el('label', { class: 'field-label', text: '日程 ID' }),
              el('input', {
                class: 'input mono',
                value: item.id,
                placeholder: '例如 complete / partial',
                onInput: (ev) => {
                  item.id = ev.target.value.trim();
                },
              }),
            ),
            el(
              'div',
              { class: 'field' },
              el('label', { class: 'field-label', text: '绑定模拟器' }),
              el('input', {
                class: 'input mono',
                value: item.emulator,
                placeholder: '例如 serial',
                onInput: (ev) => {
                  item.emulator = ev.target.value.trim();
                },
              }),
            ),
            el(
              'div',
              { class: 'field' },
              el('label', { class: 'field-label', text: '关联队列（留空为独占日程）' }),
              el(
                'select',
                {
                  class: 'select',
                  value: item.queue || '',
                  onChange: (ev) => {
                    item.queue = ev.target.value || null;
                  },
                },
                el('option', { value: '', selected: !item.queue, text: '无（独占单账号/直接绑定）' }),
                (draft.queues || []).map((q) =>
                  el('option', { value: q.id, selected: item.queue === q.id, text: `${q.id}（${q.rounds} 轮）` }),
                ),
              ),
            ),
            el(
              'div',
              { class: 'field' },
              el('label', { class: 'field-label', text: '状态' }),
              el(
                'label',
                { class: 'toggle' },
                el('input', {
                  type: 'checkbox',
                  checked: item.enabled,
                  onChange: (ev) => {
                    item.enabled = ev.target.checked;
                  },
                }),
                el('span', { text: '启用定时触发' }),
              ),
            ),
          ),
        );

        body.appendChild(
          el(
            'div',
            { class: 'field' },
            el('label', { class: 'field-label', text: '每日触发时间（HH:MM，上海时间，输入后按空格添加）' }),
            tagListInput({
              values: item.times,
              placeholder: '例如 02:40 07:40 15:40 19:40',
              onChange: (nextTimes) => {
                item.times = nextTimes;
              },
            }),
          ),
        );

        body.appendChild(
          el(
            'div',
            { class: 'field' },
            el('label', { class: 'field-label', text: '生效星期' }),
            el(
              'div',
              { class: 'weekday-pills' },
              WEEKDAYS.map((w) => {
                const active = (item.weekdays || []).includes(w.id);
                return el(
                  'button',
                  {
                    type: 'button',
                    class: `day-pill ${active ? 'active' : ''}`,
                    onClick: () => {
                      if (active) {
                        item.weekdays = item.weekdays.filter((d) => d !== w.id);
                      } else {
                        item.weekdays = [...item.weekdays, w.id].sort((a, b) => a - b);
                      }
                      renderForm();
                    },
                  },
                  w.label,
                );
              }),
            ),
          ),
        );

        // Members editor
        body.appendChild(el('div', { class: 'divider' }));
        body.appendChild(
          el(
            'div',
            { class: 'section-bar' },
            el('span', { class: 'field-label', text: '参与账号与方案' }),
            el(
              'button',
              {
                class: 'btn xs',
                type: 'button',
                onClick: () => {
                  const unused = profiles.find((p) => !item.members.some((m) => m.account === p.name)) || profiles[0];
                  if (!unused) return;
                  item.members.push({
                    account: unused.name,
                    scheme: (unused.schemes && unused.schemes[0] && unused.schemes[0].id) || '',
                  });
                  renderForm();
                },
              },
              icon('plus', 12),
              '添加成员',
            ),
          ),
        );

        const memberList = el('div', { class: 'list' });
        item.members.forEach((m, mi) => {
          const prof = profiles.find((p) => p.name === m.account);
          const schemes = (prof && prof.schemes) || [];
          memberList.appendChild(
            el(
              'div',
              { class: 'list-item' },
              el(
                'div',
                { class: 'btn-group' },
                el(
                  'select',
                  {
                    class: 'select',
                    value: m.account,
                    onChange: (ev) => {
                      m.account = ev.target.value;
                      const np = profiles.find((p) => p.name === m.account);
                      m.scheme = (np && np.schemes && np.schemes[0] && np.schemes[0].id) || '';
                      renderForm();
                    },
                  },
                  profiles.map((p) => el('option', { value: p.name, selected: p.name === m.account, text: p.name })),
                ),
                el(
                  'select',
                  {
                    class: 'select',
                    value: m.scheme,
                    onChange: (ev) => {
                      m.scheme = ev.target.value;
                    },
                  },
                  schemes.map((s) => el('option', { value: s.id, selected: s.id === m.scheme, text: s.id })),
                ),
              ),
              el(
                'button',
                {
                  class: 'btn danger xs',
                  type: 'button',
                  onClick: () => {
                    item.members.splice(mi, 1);
                    renderForm();
                  },
                },
                '移除',
              ),
            ),
          );
        });
        body.appendChild(memberList);
      };

      const apply = () => {
        if (!item.id) {
          toast('请填写日程 ID', 'err');
          return;
        }
        if (!item.emulator) {
          toast('请填写绑定模拟器名称', 'err');
          return;
        }
        item.times = (item.times || []).map((t) => String(t).trim()).filter(Boolean);
        if (!isNew && origId && origId !== item.id) {
          appState.planningRenames[origId] = item.id;
        }
        if (isNew) draft.schedules.push(item);
        else draft.schedules[idx] = item;
        closeDrawer();
        markDirty();
      };

      renderForm();
      openDrawer({
        title: isNew ? '新建日程' : `编辑日程 · ${origId}`,
        subtitle: '修改后请点击底部「保存排期」生效',
        body,
        footer: [
          el('button', { class: 'btn', type: 'button', onClick: closeDrawer }, '取消'),
          el('button', { class: 'btn primary', type: 'button', onClick: apply }, '应用到草稿'),
        ],
      });
    };

    const openQueueDrawer = (existing, idx) => {
      const isNew = idx == null;
      const item = existing
        ? deepClone(existing)
        : {
            id: '',
            accounts: profiles.filter((p) => p.enabled).map((p) => p.name),
            rounds: 2,
          };

      const body = el('div', { class: 'list' });
      const renderForm = () => {
        clear(body);
        body.appendChild(
          el(
            'div',
            { class: 'form-grid' },
            el(
              'div',
              { class: 'field' },
              el('label', { class: 'field-label', text: '队列 ID' }),
              el('input', {
                class: 'input mono',
                value: item.id,
                placeholder: '例如 serial-complete',
                onInput: (ev) => {
                  item.id = ev.target.value.trim();
                },
              }),
            ),
            el(
              'div',
              { class: 'field' },
              el('label', { class: 'field-label', text: '执行轮次' }),
              el(
                'select',
                {
                  class: 'select',
                  value: String(item.rounds),
                  onChange: (ev) => {
                    item.rounds = Number(ev.target.value);
                  },
                },
                el('option', { value: '2', selected: item.rounds === 2, text: '2 轮（先全部基建，再其余任务）' }),
                el('option', { value: '1', selected: item.rounds === 1, text: '1 轮（逐个账号跑完全套）' }),
              ),
            ),
          ),
        );

        body.appendChild(el('div', { class: 'field-label', text: '账号串行顺序' }));
        const list = el('div', { class: 'list' });
        item.accounts.forEach((acc, ai) => {
          list.appendChild(
            el(
              'div',
              { class: 'list-item' },
              el('span', { class: 'mono', text: `${ai + 1}. ${acc}` }),
              el(
                'div',
                { class: 'btn-group' },
                ai > 0
                  ? el(
                      'button',
                      {
                        class: 'btn xs',
                        type: 'button',
                        onClick: () => {
                          [item.accounts[ai - 1], item.accounts[ai]] = [item.accounts[ai], item.accounts[ai - 1]];
                          renderForm();
                        },
                      },
                      '↑',
                    )
                  : null,
                ai < item.accounts.length - 1
                  ? el(
                      'button',
                      {
                        class: 'btn xs',
                        type: 'button',
                        onClick: () => {
                          [item.accounts[ai + 1], item.accounts[ai]] = [item.accounts[ai], item.accounts[ai + 1]];
                          renderForm();
                        },
                      },
                      '↓',
                    )
                  : null,
                el(
                  'button',
                  {
                    class: 'btn danger xs',
                    type: 'button',
                    onClick: () => {
                      item.accounts.splice(ai, 1);
                      renderForm();
                    },
                  },
                  '移除',
                ),
              ),
            ),
          );
        });
        body.appendChild(list);

        const missing = profiles.filter((p) => !item.accounts.includes(p.name));
        if (missing.length > 0) {
          body.appendChild(
            el(
              'div',
              { class: 'chips' },
              missing.map((p) =>
                el(
                  'button',
                  {
                    class: 'btn xs',
                    type: 'button',
                    onClick: () => {
                      item.accounts.push(p.name);
                      renderForm();
                    },
                  },
                  `+ ${p.name}`,
                ),
              ),
            ),
          );
        }
      };

      const apply = () => {
        if (!item.id) {
          toast('请填写队列 ID', 'err');
          return;
        }
        if (isNew) draft.queues.push(item);
        else draft.queues[idx] = item;
        closeDrawer();
        markDirty();
      };

      renderForm();
      openDrawer({
        title: isNew ? '新建串行队列' : `编辑队列 · ${item.id}`,
        body,
        footer: [
          el('button', { class: 'btn', type: 'button', onClick: closeDrawer }, '取消'),
          el('button', { class: 'btn primary', type: 'button', onClick: apply }, '应用到草稿'),
        ],
      });
    };

    // Section 1: Schedules
    container.appendChild(
      el(
        'div',
        { class: 'section-bar' },
        el('h2', { class: 'section-title', text: `定时排期表 (${draft.schedules.length})` }),
        el(
          'button',
          { class: 'btn primary sm', type: 'button', onClick: () => openScheduleDrawer(null, null) },
          icon('plus', 14),
          '新建日程',
        ),
      ),
    );

    if (draft.schedules.length === 0) {
      container.appendChild(el('div', { class: 'empty', text: '暂无定时排期' }));
    } else {
      const sGrid = el('div', { class: 'grid-2' });
      draft.schedules.forEach((sched, idx) => {
        sGrid.appendChild(
          el(
            'div',
            { class: 'card' },
            el(
              'div',
              { class: 'card-head' },
              el(
                'div',
                null,
                el(
                  'h3',
                  { class: 'card-title' },
                  sched.id,
                  el('span', {
                    class: `badge ${sched.enabled ? 'ok' : ''}`,
                    text: sched.enabled ? '已启用' : '已停用',
                  }),
                  sched.queue
                    ? el('span', { class: 'badge accent', text: `队列 ${sched.queue}` })
                    : el('span', { class: 'badge', text: '独占' }),
                ),
                el('div', { class: 'card-sub mono', text: `MuMu: ${sched.emulator}` }),
              ),
              el(
                'label',
                { class: 'toggle' },
                el('input', {
                  type: 'checkbox',
                  checked: sched.enabled,
                  onChange: (ev) => {
                    sched.enabled = ev.target.checked;
                    markDirty();
                  },
                }),
              ),
            ),
            el(
              'div',
              { class: 'list' },
              el(
                'div',
                { class: 'chips' },
                (sched.times || []).map((t) => el('span', { class: 'badge mono accent', text: t })),
              ),
              el(
                'div',
                { class: 'weekday-pills' },
                WEEKDAYS.map((w) =>
                  el('span', {
                    class: `day-pill ${(sched.weekdays || []).includes(w.id) ? 'active' : ''}`,
                    text: w.label,
                  }),
                ),
              ),
              el(
                'div',
                { class: 'chips' },
                (sched.members || []).map((m) =>
                  el('span', { class: 'badge', text: `${m.account} → ${m.scheme}` }),
                ),
              ),
              el(
                'div',
                { class: 'account-actions' },
                el(
                  'button',
                  {
                    class: 'btn sm',
                    type: 'button',
                    disabled: appState.planningDirty,
                    title: appState.planningDirty ? '请先保存排期修改' : '立即触发本排期',
                    onClick: async () => {
                      const busy = window.PlannerViewsDispatch.findBusyEmulatorRun(appState, sched.emulator);
                      if (busy && !busy.preemptible) {
                        const ok = await confirmDialog({
                          title: `模拟器「${busy.emulator}」正被占用`,
                          message: `当前正执行「${busy.profile}（${busy.scheme}，不可让位）」。继续提交不会打断当前任务，而是将「${sched.id}」排入队列，待其结束后自动执行。是否加入队列？`,
                          confirmText: '加入排队队列',
                        });
                        if (!ok) return;
                      }
                      try {
                        const now = Math.floor(Date.now() / 1000);
                        await call('schedule.run', {
                          schedule_id: sched.id,
                          idempotency_key: makeId('sched'),
                          expires_at: now + 4 * 3600,
                        });
                        if (busy && !busy.preemptible) {
                          toast(
                            `已加入排队队列：${sched.id}（模拟器 ${busy.emulator} 正被 ${busy.profile} 占用，将在其结束后执行）`,
                            'warn',
                          );
                        } else {
                          toast(`已触发整批日程：${sched.id}`, 'ok');
                        }
                        await appState.refreshAll();
                      } catch (err) {
                        toast(err.message, 'err');
                      }
                    },
                  },
                  icon('play', 12),
                  '立即整批执行',
                ),
                el(
                  'button',
                  {
                    class: 'btn sm',
                    type: 'button',
                    onClick: () =>
                      window.PlannerViewsDashboard.openDispatchDrawer(appState, {
                        mode: 'override',
                        scheduleId: sched.id,
                      }),
                  },
                  '单次覆盖',
                ),
                el(
                  'button',
                  { class: 'btn sm', type: 'button', onClick: () => openScheduleDrawer(sched, idx) },
                  '编辑',
                ),
                el(
                  'button',
                  {
                    class: 'btn danger sm',
                    type: 'button',
                    onClick: async () => {
                      const ok = await confirmDialog({
                        title: `删除日程 ${sched.id}`,
                        message: '删除后请点击「保存排期」生效。',
                        confirmText: '删除',
                        danger: true,
                      });
                      if (!ok) return;
                      draft.schedules.splice(idx, 1);
                      markDirty();
                    },
                  },
                  '删除',
                ),
              ),
            ),
          ),
        );
      });
      container.appendChild(sGrid);
    }

    // Section 2: Queue Templates
    container.appendChild(
      el(
        'div',
        { class: 'section-bar' },
        el('h2', { class: 'section-title', text: `串行队列模板 (${draft.queues.length})` }),
        el(
          'button',
          { class: 'btn sm', type: 'button', onClick: () => openQueueDrawer(null, null) },
          icon('plus', 14),
          '新建队列',
        ),
      ),
    );

    if (draft.queues.length === 0) {
      container.appendChild(el('div', { class: 'empty', text: '暂无队列模板' }));
    } else {
      const qGrid = el('div', { class: 'grid-2' });
      draft.queues.forEach((q, idx) => {
        qGrid.appendChild(
          el(
            'div',
            { class: 'card' },
            el(
              'div',
              { class: 'card-head' },
              el(
                'h3',
                { class: 'card-title' },
                q.id,
                el('span', {
                  class: 'badge violet',
                  text: q.rounds === 2 ? '2 轮（先基建）' : '1 轮（全套）',
                }),
              ),
              el(
                'div',
                { class: 'btn-group' },
                el('button', { class: 'btn sm', type: 'button', onClick: () => openQueueDrawer(q, idx) }, '编辑'),
                el(
                  'button',
                  {
                    class: 'btn danger sm',
                    type: 'button',
                    onClick: async () => {
                      const ok = await confirmDialog({
                        title: `删除队列 ${q.id}`,
                        message: '若有日程引用此队列，保存前请先调整对应日程。',
                        confirmText: '删除',
                        danger: true,
                      });
                      if (!ok) return;
                      draft.queues.splice(idx, 1);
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
              (q.accounts || []).map((acc, i) => el('span', { class: 'badge mono', text: `${i + 1}. ${acc}` })),
            ),
          ),
        );
      });
      container.appendChild(qGrid);
    }

    if (appState.planningDirty) {
      container.appendChild(
        el(
          'div',
          { class: 'dirty-bar' },
          el('span', { text: '排期与队列有未保存的改动' }),
          el(
            'div',
            { class: 'btn-group' },
            el(
              'button',
              {
                class: 'btn',
                type: 'button',
                onClick: () => {
                  appState.planningDraft = null;
                  appState.planningRenames = {};
                  appState.planningDirty = false;
                  appState.render();
                },
              },
              '放弃改动',
            ),
            el('button', { class: 'btn primary', type: 'button', onClick: savePlanning }, '保存排期'),
          ),
        ),
      );
    }

    return container;
  }

  window.PlannerViewsPlanning = { renderPlanning };
})();
