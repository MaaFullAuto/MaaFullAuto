(() => {
  'use strict';

  const { el, icon, toast, openDrawer, closeDrawer, openModal, closeModal, taskPicker } =
    window.PlannerUI;
  const { fmtShortTime, taskShort } = window.PlannerSchema;
  const { call, makeId } = window.PlannerRpc;

  function findBusyEmulatorRun(appState, emulatorName) {
    if (!emulatorName) return null;
    const activeRuns = (appState.status && appState.status.active_runs) || [];
    const target = String(emulatorName).toLowerCase();
    const run = activeRuns.find((r) => String(r.emulator || '').toLowerCase() === target);
    if (!run) return null;
    const ds = appState.dailyStatus && appState.dailyStatus[run.profile];
    const occ = ds && (ds.occurrences || []).find((o) => o.phase === 'running' || o.phase === 'preparing');
    return {
      profile: run.profile,
      scheme: run.scheme,
      emulator: run.emulator,
      preemptible: Boolean(occ && occ.preemptible),
    };
  }

  function busyNoticeNode(busy, incomingPreemptible) {
    if (!busy) return null;
    const msg = busy.preemptible
      ? incomingPreemptible
        ? `模拟器「${busy.emulator}」当前正运行可让位任务「${busy.profile}（${busy.scheme}）」：本任务同样为可让位，将排队在其结束后执行。`
        : `模拟器「${busy.emulator}」当前正运行可让位任务「${busy.profile}（${busy.scheme}）」：提交后将请求其安全让位并随后启动本任务。`
      : `模拟器「${busy.emulator}」当前正被「${busy.profile}（${busy.scheme}，不可让位）」占用：现在提交不会打断当前任务，而是排入队列在其结束后自动执行（超过有效期则自动过期）。`;
    return el('div', { class: 'busy-notice' }, icon('alert', 15), el('span', { text: msg }));
  }

  function openPostponeModal(accountName, occ, revision, refresh) {
    let minutes = 30;
    const inp = el('input', {
      class: 'input mono',
      type: 'number',
      min: '1',
      max: '1440',
      value: String(minutes),
      onInput: (ev) => {
        minutes = Number(ev.target.value) || 0;
      },
    });
    const submit = async () => {
      if (minutes <= 0) {
        toast('推迟分钟数需大于 0', 'err');
        return;
      }
      const targetTs = Math.max(occ.due_at, Math.floor(Date.now() / 1000)) + minutes * 60;
      if (occ.expires_at && targetTs >= occ.expires_at) {
        toast(`推迟时间不能超过原过期时间（${fmtShortTime(occ.expires_at)}）`, 'err');
        return;
      }
      try {
        await call('daily.postpone', {
          profile: accountName,
          idempotency_key: makeId('postpone'),
          occurrence_id: occ.occurrence_id || occ.id,
          expected_revision: revision,
          expected_state_version: occ.state_version ?? 0,
          not_before: targetTs,
        });
        closeModal();
        toast(`已将 ${accountName} 的日程推迟 ${minutes} 分钟`, 'ok');
        await refresh();
      } catch (err) {
        toast(err.message, 'err');
      }
    };
    openModal({
      title: `推迟日程 · ${accountName}`,
      body: [
        el('div', {
          class: 'card-sub',
          text: `原触发时间：${fmtShortTime(occ.due_at)} · 原过期：${fmtShortTime(occ.expires_at)}`,
        }),
        el('div', { class: 'field' }, el('label', { class: 'field-label', text: '推迟分钟数' }), inp),
      ],
      footer: [
        el('button', { class: 'btn', type: 'button', onClick: closeModal }, '取消'),
        el('button', { class: 'btn primary', type: 'button', onClick: submit }, '确认推迟'),
      ],
    });
  }

  // Unified Composable Dispatch Drawer: Run Now / Preemptible / After Follow-up / One-Shot Override / Batch Run
  function openDispatchDrawer(appState, initial = {}) {
    const profiles = (appState.summary && appState.summary.profiles) || [];
    const schedules = (appState.summary && appState.summary.planning && appState.summary.planning.schedules) || [];
    const queues = (appState.summary && appState.summary.planning && appState.summary.planning.queues) || [];
    const enabledProfiles = profiles.filter((p) => p.enabled);

    let mode = initial.mode || 'run'; // 'run' | 'override' | 'batch'
    let selectedProfile = initial.profile || (enabledProfiles[0] && enabledProfiles[0].name) || '';
    let runSource = initial.inlineTasks ? 'inline' : 'scheme'; // 'scheme' | 'inline'
    let selectedScheme = '';
    let inlineId = initial.inlineId || '临时任务';
    let inlineTasks = initial.inlineTasks ? [...initial.inlineTasks] : ['fight', 'recruit', 'credit', 'rewards'];
    let preemptible = Boolean(initial.preemptible);
    let expireHours = 4;
    let delayMinutes = 0;

    // Follow-up ("after") state
    let useAfter = Boolean(initial.useAfter);
    let afterScheduleId = schedules[0] ? schedules[0].id : '';
    let afterProfile = '';
    let afterCondition = 'completed';

    // One-shot override state
    let ovScheduleId = initial.scheduleId || (schedules[0] ? schedules[0].id : '');
    let ovProfile = initial.profile || '';
    let ovMode = 'tasks'; // 'scheme' | 'tasks'
    let ovScheme = '';
    let ovTasks = ['fight', 'recruit', 'credit', 'rewards'];
    let ovMedicine = '';
    let ovOriginium = '';
    let ovAnnihilation = '';
    let ovExpireHours = 24;

    // Batch run state
    let batchKind = 'schedule'; // 'schedule' | 'queue'
    let batchScheduleId = schedules[0] ? schedules[0].id : '';
    let batchQueueId = queues[0] ? queues[0].id : '';

    const syncDefaultScheme = () => {
      const p = profiles.find((x) => x.name === selectedProfile);
      const list = (p && p.schemes) || [];
      if (!list.some((s) => s.id === selectedScheme)) {
        selectedScheme = list[0] ? list[0].id : '';
      }
    };
    syncDefaultScheme();

    const bodyWrap = el('div', { class: 'list' });
    const footWrap = el('div', { class: 'btn-group' });

    const submit = async () => {
      const now = Math.floor(Date.now() / 1000);
      try {
        if (mode === 'run') {
          if (!selectedProfile) throw new Error('请选择目标账号');
          const params = {
            profile: selectedProfile,
            idempotency_key: makeId('daily-run'),
            expires_at: now + Math.max(1, expireHours) * 3600,
          };
          if (preemptible) params.preemptible = true;
          if (delayMinutes > 0) params.not_before = now + delayMinutes * 60;
          if (runSource === 'scheme') {
            if (!selectedScheme) throw new Error('该账号暂无方案，请切到自定义任务');
            params.schedule_id = selectedScheme;
          } else {
            if (inlineTasks.length === 0) throw new Error('请至少选择一个任务');
            params.inline = { id: inlineId.trim() || '临时任务', tasks: inlineTasks };
          }
          if (useAfter) {
            if (!afterScheduleId) throw new Error('请选择前置日程');
            const after = { schedule_id: afterScheduleId, condition: afterCondition };
            if (afterProfile) after.profile = afterProfile;
            params.after = after;
          }
          const targetProf = profiles.find((x) => x.name === selectedProfile);
          const busy = !useAfter && delayMinutes <= 0
            ? findBusyEmulatorRun(appState, targetProf && targetProf.emulatorName)
            : null;
          await call('daily.run', params);
          if (useAfter) {
            toast(`已登记后置衔接：待 ${afterScheduleId} 结束后执行 ${selectedProfile}`, 'ok');
          } else if (busy && (!busy.preemptible || preemptible)) {
            toast(
              `已加入排队队列：${selectedProfile}（模拟器 ${busy.emulator} 正被 ${busy.profile} 占用，将在其结束后执行）`,
              'warn',
            );
          } else {
            toast(`已派发 ${selectedProfile} 的临时调度${preemptible ? '（可让位）' : ''}`, 'ok');
          }
        } else if (mode === 'override') {
          if (!ovScheduleId) throw new Error('请选择目标日程');
          const params = { schedule_id: ovScheduleId };
          if (ovProfile) params.profile = ovProfile;
          if (ovMode === 'scheme' && ovScheme) params.scheme = ovScheme;
          if (ovMode === 'tasks' && ovTasks.length > 0) params.tasks = ovTasks;
          const policy = {};
          const fight = {};
          if (ovMedicine !== '') fight.medicine = Number(ovMedicine);
          if (ovOriginium !== '') fight.originium = Number(ovOriginium);
          if (ovAnnihilation === 'true') fight.annihilation = true;
          if (ovAnnihilation === 'false') fight.annihilation = false;
          if (Object.keys(fight).length > 0) policy.fight = fight;
          if (Object.keys(policy).length > 0) params.policy = policy;
          if (!params.scheme && !params.tasks && !params.policy) {
            throw new Error('请至少设置方案、任务列表或策略覆盖中的一项');
          }
          if (ovExpireHours > 0) params.expires_at = now + ovExpireHours * 3600;
          await call('daily.override.set', params);
          toast(`已为日程 ${ovScheduleId} 设置单次覆盖`, 'ok');
        } else {
          const isSched = batchKind === 'schedule';
          const targetId = isSched ? batchScheduleId : batchQueueId;
          if (!targetId) throw new Error('请选择要执行的日程或队列');
          const params = {
            idempotency_key: makeId(isSched ? 'sched-run' : 'queue-run'),
            expires_at: now + Math.max(1, expireHours) * 3600,
          };
          if (isSched) params.schedule_id = targetId;
          else params.queue_id = targetId;
          if (preemptible) params.preemptible = true;
          if (delayMinutes > 0) params.not_before = now + delayMinutes * 60;
          if (isSched && useAfter) {
            if (!afterScheduleId) throw new Error('请选择前置日程');
            const after = { schedule_id: afterScheduleId, condition: afterCondition };
            if (afterProfile) after.profile = afterProfile;
            params.after = after;
          }
          const targetSched = isSched
            ? schedules.find((s) => s.id === targetId)
            : schedules.find((s) => s.queue === targetId);
          const busy = !(isSched && useAfter) && delayMinutes <= 0
            ? findBusyEmulatorRun(appState, targetSched && targetSched.emulator)
            : null;
          await call(isSched ? 'schedule.run' : 'queue.run', params);
          if (isSched && useAfter) {
            toast(`已登记整批后置衔接：待 ${afterScheduleId} 结束后执行 ${targetId}`, 'ok');
          } else if (busy && (!busy.preemptible || preemptible)) {
            toast(
              `已加入排队队列：${targetId}（模拟器 ${busy.emulator} 正被 ${busy.profile} 占用，将在其结束后执行）`,
              'warn',
            );
          } else {
            toast(`已提交整批任务：${targetId}`, 'ok');
          }
        }
        closeDrawer();
        await appState.refreshAll();
      } catch (err) {
        toast(err.message, 'err');
      }
    };

    const renderBody = () => {
      window.PlannerUI.clear(bodyWrap);
      window.PlannerUI.clear(footWrap);

      bodyWrap.appendChild(
        el(
          'div',
          { class: 'tabs' },
          [
            ['run', '临时加班 / 衔接'],
            ['override', '单次日程覆盖'],
            ['batch', '整批日程 / 队列'],
          ].map(([id, label]) =>
            el(
              'button',
              {
                type: 'button',
                class: `tab ${mode === id ? 'active' : ''}`,
                onClick: () => {
                  mode = id;
                  renderBody();
                },
              },
              label,
            ),
          ),
        ),
      );

      if (mode === 'run') {
        const curProf = profiles.find((p) => p.name === selectedProfile);
        const schemeList = (curProf && curProf.schemes) || [];
        const runBusy = !useAfter && delayMinutes <= 0
          ? findBusyEmulatorRun(appState, curProf && curProf.emulatorName)
          : null;
        if (runBusy) {
          bodyWrap.appendChild(busyNoticeNode(runBusy, preemptible));
        }
        bodyWrap.appendChild(
          el(
            'div',
            { class: 'form-grid' },
            el(
              'div',
              { class: 'field' },
              el('label', { class: 'field-label', text: '目标账号' }),
              el(
                'select',
                {
                  class: 'select',
                  value: selectedProfile,
                  onChange: (ev) => {
                    selectedProfile = ev.target.value;
                    syncDefaultScheme();
                    renderBody();
                  },
                },
                enabledProfiles.map((p) =>
                  el('option', { value: p.name, selected: p.name === selectedProfile, text: p.name }),
                ),
              ),
            ),
            el(
              'div',
              { class: 'field' },
              el('label', { class: 'field-label', text: '任务来源' }),
              el(
                'select',
                {
                  class: 'select',
                  value: runSource,
                  onChange: (ev) => {
                    runSource = ev.target.value;
                    renderBody();
                  },
                },
                el('option', { value: 'scheme', selected: runSource === 'scheme', text: '复用已有方案' }),
                el('option', { value: 'inline', selected: runSource === 'inline', text: '临时自定义任务' }),
              ),
            ),
          ),
        );

        if (runSource === 'scheme') {
          bodyWrap.appendChild(
            el(
              'div',
              { class: 'field' },
              el('label', { class: 'field-label', text: '选择方案' }),
              el(
                'select',
                {
                  class: 'select',
                  value: selectedScheme,
                  onChange: (ev) => {
                    selectedScheme = ev.target.value;
                  },
                },
                schemeList.length > 0
                  ? schemeList.map((s) =>
                      el('option', {
                        value: s.id,
                        selected: s.id === selectedScheme,
                        text: `${s.id}（${(s.tasks || []).map(taskShort).join(' → ')}）`,
                      }),
                    )
                  : el('option', { value: '', text: '暂无方案，请切换为自定义任务' }),
              ),
            ),
          );
        } else {
          bodyWrap.appendChild(
            el(
              'div',
              { class: 'field' },
              el('label', { class: 'field-label', text: '临时方案名称' }),
              el('input', {
                class: 'input',
                value: inlineId,
                onInput: (ev) => {
                  inlineId = ev.target.value;
                },
              }),
            ),
          );
          bodyWrap.appendChild(
            taskPicker(inlineTasks, (next) => {
              inlineTasks = next;
            }),
          );
        }

        bodyWrap.appendChild(el('div', { class: 'divider' }));
        bodyWrap.appendChild(
          el(
            'div',
            { class: 'form-grid' },
            el(
              'div',
              { class: 'field' },
              el('label', { class: 'field-label', text: '延迟启动（分钟，0 为立即）' }),
              el('input', {
                class: 'input mono',
                type: 'number',
                min: '0',
                value: String(delayMinutes),
                onInput: (ev) => {
                  delayMinutes = Number(ev.target.value) || 0;
                },
              }),
            ),
            el(
              'div',
              { class: 'field' },
              el('label', { class: 'field-label', text: '有效期限（小时）' }),
              el('input', {
                class: 'input mono',
                type: 'number',
                min: '1',
                value: String(expireHours),
                onInput: (ev) => {
                  expireHours = Number(ev.target.value) || 4;
                },
              }),
            ),
          ),
        );

        bodyWrap.appendChild(
          el(
            'label',
            { class: 'toggle' },
            el('input', {
              type: 'checkbox',
              checked: preemptible,
              onChange: (ev) => {
                preemptible = ev.target.checked;
              },
            }),
            el('span', { text: '允许让位给到期的周期日程（preemptible）' }),
          ),
        );

        bodyWrap.appendChild(
          el(
            'label',
            { class: 'toggle' },
            el('input', {
              type: 'checkbox',
              checked: useAfter,
              onChange: (ev) => {
                useAfter = ev.target.checked;
                renderBody();
              },
            }),
            el('span', { text: '作为后置衔接：等待某日程结束后再触发（after）' }),
          ),
        );

        if (useAfter) {
          bodyWrap.appendChild(
            el(
              'div',
              { class: 'account-box' },
              el(
                'div',
                { class: 'form-grid' },
                el(
                  'div',
                  { class: 'field' },
                  el('label', { class: 'field-label', text: '前置日程' }),
                  el(
                    'select',
                    {
                      class: 'select',
                      value: afterScheduleId,
                      onChange: (ev) => {
                        afterScheduleId = ev.target.value;
                      },
                    },
                    schedules.map((s) =>
                      el('option', { value: s.id, selected: s.id === afterScheduleId, text: s.id }),
                    ),
                  ),
                ),
                el(
                  'div',
                  { class: 'field' },
                  el('label', { class: 'field-label', text: '前置账号（可留空绑定整批）' }),
                  el(
                    'select',
                    {
                      class: 'select',
                      value: afterProfile,
                      onChange: (ev) => {
                        afterProfile = ev.target.value;
                      },
                    },
                    el('option', { value: '', selected: afterProfile === '', text: '整批日程' }),
                    profiles.map((p) =>
                      el('option', { value: p.name, selected: p.name === afterProfile, text: p.name }),
                    ),
                  ),
                ),
                el(
                  'div',
                  { class: 'field' },
                  el('label', { class: 'field-label', text: '触发条件' }),
                  el(
                    'select',
                    {
                      class: 'select',
                      value: afterCondition,
                      onChange: (ev) => {
                        afterCondition = ev.target.value;
                      },
                    },
                    el('option', { value: 'completed', selected: afterCondition === 'completed', text: '结束即触发（completed）' }),
                    el('option', { value: 'succeeded', selected: afterCondition === 'succeeded', text: '仅成功后触发（succeeded）' }),
                  ),
                ),
              ),
            ),
          );
        }
      } else if (mode === 'override') {
        const targetProf = profiles.find((p) => p.name === ovProfile);
        const schemeOptions = targetProf
          ? targetProf.schemes || []
          : Array.from(new Set(profiles.flatMap((p) => (p.schemes || []).map((s) => s.id)))).map((id) => ({ id }));
        bodyWrap.appendChild(
          el('div', {
            class: 'card-sub',
            text: '单次覆盖只影响下一次触发，消费后自动清除，不会改动 TOML 配置文件。',
          }),
        );
        bodyWrap.appendChild(
          el(
            'div',
            { class: 'form-grid' },
            el(
              'div',
              { class: 'field' },
              el('label', { class: 'field-label', text: '目标日程' }),
              el(
                'select',
                {
                  class: 'select',
                  value: ovScheduleId,
                  onChange: (ev) => {
                    ovScheduleId = ev.target.value;
                  },
                },
                schedules.map((s) =>
                  el('option', { value: s.id, selected: s.id === ovScheduleId, text: `${s.id}（${s.emulator}）` }),
                ),
              ),
            ),
            el(
              'div',
              { class: 'field' },
              el('label', { class: 'field-label', text: '限定账号（留空覆盖整批）' }),
              el(
                'select',
                {
                  class: 'select',
                  value: ovProfile,
                  onChange: (ev) => {
                    ovProfile = ev.target.value;
                    renderBody();
                  },
                },
                el('option', { value: '', selected: ovProfile === '', text: '整个队列/日程' }),
                enabledProfiles.map((p) =>
                  el('option', { value: p.name, selected: p.name === ovProfile, text: p.name }),
                ),
              ),
            ),
          ),
        );
        bodyWrap.appendChild(
          el(
            'div',
            { class: 'tabs' },
            el(
              'button',
              {
                type: 'button',
                class: `tab ${ovMode === 'tasks' ? 'active' : ''}`,
                onClick: () => {
                  ovMode = 'tasks';
                  renderBody();
                },
              },
              '覆盖任务列表',
            ),
            el(
              'button',
              {
                type: 'button',
                class: `tab ${ovMode === 'scheme' ? 'active' : ''}`,
                onClick: () => {
                  ovMode = 'scheme';
                  renderBody();
                },
              },
              '切换为其它方案',
            ),
          ),
        );
        if (ovMode === 'scheme') {
          bodyWrap.appendChild(
            el(
              'div',
              { class: 'field' },
              el('label', { class: 'field-label', text: '替换为方案' }),
              el(
                'select',
                {
                  class: 'select',
                  value: ovScheme,
                  onChange: (ev) => {
                    ovScheme = ev.target.value;
                  },
                },
                el('option', { value: '', text: '不切换方案（仅覆盖下方策略）' }),
                schemeOptions.map((s) => el('option', { value: s.id, selected: s.id === ovScheme, text: s.id })),
              ),
            ),
          );
        } else {
          bodyWrap.appendChild(
            taskPicker(ovTasks, (next) => {
              ovTasks = next;
            }),
          );
        }
        bodyWrap.appendChild(
          el(
            'div',
            { class: 'form-grid' },
            el(
              'div',
              { class: 'field' },
              el('label', { class: 'field-label', text: '临时理智药上限（可选）' }),
              el('input', {
                class: 'input mono',
                type: 'number',
                min: '0',
                placeholder: '不覆盖',
                value: ovMedicine,
                onInput: (ev) => {
                  ovMedicine = ev.target.value;
                },
              }),
            ),
            el(
              'div',
              { class: 'field' },
              el('label', { class: 'field-label', text: '临时碎石上限（可选）' }),
              el('input', {
                class: 'input mono',
                type: 'number',
                min: '0',
                placeholder: '不覆盖',
                value: ovOriginium,
                onInput: (ev) => {
                  ovOriginium = ev.target.value;
                },
              }),
            ),
            el(
              'div',
              { class: 'field' },
              el('label', { class: 'field-label', text: '临时剿灭开关' }),
              el(
                'select',
                {
                  class: 'select',
                  value: ovAnnihilation,
                  onChange: (ev) => {
                    ovAnnihilation = ev.target.value;
                  },
                },
                el('option', { value: '', selected: ovAnnihilation === '', text: '保持默认' }),
                el('option', { value: 'true', selected: ovAnnihilation === 'true', text: '开启剿灭' }),
                el('option', { value: 'false', selected: ovAnnihilation === 'false', text: '跳过剿灭' }),
              ),
            ),
            el(
              'div',
              { class: 'field' },
              el('label', { class: 'field-label', text: '覆盖有效期（小时，0 不限时）' }),
              el('input', {
                class: 'input mono',
                type: 'number',
                min: '0',
                value: String(ovExpireHours),
                onInput: (ev) => {
                  ovExpireHours = Number(ev.target.value) || 0;
                },
              }),
            ),
          ),
        );
      } else {
        bodyWrap.appendChild(
          el(
            'div',
            { class: 'form-grid' },
            el(
              'div',
              { class: 'field' },
              el('label', { class: 'field-label', text: '执行粒度' }),
              el(
                'select',
                {
                  class: 'select',
                  value: batchKind,
                  onChange: (ev) => {
                    batchKind = ev.target.value;
                    renderBody();
                  },
                },
                el('option', { value: 'schedule', selected: batchKind === 'schedule', text: '按排期表整批（schedule.run）' }),
                el('option', { value: 'queue', selected: batchKind === 'queue', text: '按队列模板（queue.run）' }),
              ),
            ),
            el(
              'div',
              { class: 'field' },
              el('label', { class: 'field-label', text: batchKind === 'schedule' ? '选择日程' : '选择队列' }),
              batchKind === 'schedule'
                ? el(
                    'select',
                    {
                      class: 'select',
                      value: batchScheduleId,
                      onChange: (ev) => {
                        batchScheduleId = ev.target.value;
                      },
                    },
                    schedules.map((s) =>
                      el('option', { value: s.id, selected: s.id === batchScheduleId, text: `${s.id}（${s.members.length} 账号）` }),
                    ),
                  )
                : el(
                    'select',
                    {
                      class: 'select',
                      value: batchQueueId,
                      onChange: (ev) => {
                        batchQueueId = ev.target.value;
                        renderBody();
                      },
                    },
                    queues.map((q) =>
                      el('option', { value: q.id, selected: q.id === batchQueueId, text: `${q.id}（${q.rounds} 轮）` }),
                    ),
                  ),
            ),
          ),
        );
        const curBatchSched =
          batchKind === 'schedule'
            ? schedules.find((s) => s.id === batchScheduleId)
            : schedules.find((s) => s.queue === batchQueueId);
        const batchBusy = !useAfter && delayMinutes <= 0
          ? findBusyEmulatorRun(appState, curBatchSched && curBatchSched.emulator)
          : null;
        if (batchBusy) {
          bodyWrap.appendChild(busyNoticeNode(batchBusy, preemptible));
        }
        bodyWrap.appendChild(
          el(
            'label',
            { class: 'toggle' },
            el('input', {
              type: 'checkbox',
              checked: preemptible,
              onChange: (ev) => {
                preemptible = ev.target.checked;
              },
            }),
            el('span', { text: '允许让位给到期的不可让位日程（preemptible）' }),
          ),
        );
      }

      footWrap.appendChild(el('button', { class: 'btn', type: 'button', onClick: closeDrawer }, '取消'));
      footWrap.appendChild(
        el(
          'button',
          { class: 'btn primary', type: 'button', onClick: submit },
          icon('bolt', 14),
          mode === 'override' ? '保存单次覆盖' : useAfter && mode === 'run' ? '登记后置衔接' : '立即提交',
        ),
      );
    };

    renderBody();
    openDrawer({
      title: '调度控制台',
      subtitle: '临时加班 · 可让位插队 · 单次覆盖 · 后置衔接',
      body: bodyWrap,
      footer: footWrap,
    });
  }


  window.PlannerViewsDispatch = {
    openPostponeModal,
    openDispatchDrawer,
    findBusyEmulatorRun,
  };
})();
