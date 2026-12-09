(() => {
  'use strict';

  const { el, icon, toast, confirmDialog } = window.PlannerUI;
  const { fmtShortTime, fmtRelative, fmtDuration, fmtTime, taskShort, phaseMeta } = window.PlannerSchema;
  const { call, makeId } = window.PlannerRpc;
  const { openPostponeModal, openDispatchDrawer, findBusyEmulatorRun } = window.PlannerViewsDispatch;

  function renderDashboard(appState) {
    const root = el('div', { class: 'list' });
    const status = appState.status || {};
    const summary = appState.summary || {};
    const profiles = summary.profiles || [];
    const activeRuns = status.active_runs || [];
    const emulators = appState.emulators || [];
    const alerts = (appState.alerts || []).filter((a) => a.active !== false);
    const overrides = appState.overrides || [];
    const followups = appState.followups || [];

    // 1. Live Telemetry Strip
    const runningEmus = emulators.filter((e) => e.running).length;
    root.appendChild(
      el(
        'div',
        { class: 'telemetry' },
        el(
          'div',
          { class: 'metric' },
          el('div', { class: 'metric-label', text: '守护进程' }),
          el(
            'div',
            { class: 'metric-value' },
            el('span', { class: `dot ${status.draining ? 'warn' : status.config_valid === false ? 'err' : 'ok'}` }),
            status.draining ? '正在排空' : status.emulator_startup_pending ? '拉起模拟器' : '运行中',
          ),
          el('div', { class: 'metric-sub mono', text: status.pid ? `PID ${status.pid}` : '未连接' }),
        ),
        el(
          'div',
          { class: 'metric' },
          el('div', { class: 'metric-label', text: '正在执行' }),
          el(
            'div',
            { class: 'metric-value mono' },
            activeRuns.length > 0 ? el('span', { class: 'dot live' }) : null,
            `${activeRuns.length} 项`,
          ),
          el('div', {
            class: 'metric-sub',
            text: activeRuns.length > 0 ? activeRuns.map((r) => r.profile).join('、') : '当前空闲',
          }),
        ),
        el(
          'div',
          { class: 'metric' },
          el('div', { class: 'metric-label', text: 'MuMu 实例' }),
          el('div', { class: 'metric-value mono', text: `${runningEmus} / ${emulators.length}` }),
          el(
            'div',
            { class: 'chips' },
            emulators.length > 0
              ? emulators.map((e) =>
                  el('span', {
                    class: `badge ${e.running ? 'ok' : ''}`,
                    text: `${e.name}${e.running ? ' · 在线' : ' · 关闭'}`,
                  }),
                )
              : el('span', { class: 'metric-sub', text: '未检测到实例' }),
          ),
        ),
        el(
          'div',
          { class: 'metric' },
          el('div', { class: 'metric-label', text: '生效调度规则' }),
          el('div', { class: 'metric-value mono', text: `${overrides.length} 覆盖 / ${followups.length} 衔接` }),
          el('div', {
            class: 'metric-sub',
            text: alerts.length > 0 ? `${alerts.length} 条活跃告警` : '无告警',
          }),
        ),
      ),
    );

    // 2. Active Alerts Banner
    if (alerts.length > 0) {
      root.appendChild(
        el(
          'div',
          { class: 'alert-banner' },
          alerts.slice(0, 4).map((a) =>
            el(
              'div',
              { class: 'alert-item' },
              el(
                'div',
                null,
                a.profile ? el('span', { class: 'badge err', text: a.profile }) : null,
                ' ',
                a.message || a.reason || a.kind || '系统告警',
              ),
              a.timestamp ? el('span', { class: 'card-sub mono', text: fmtTime(a.timestamp) }) : null,
            ),
          ),
        ),
      );
    }

    // 3. Active Runs Hero Banner
    if (activeRuns.length > 0) {
      root.appendChild(
        el(
          'div',
          { class: 'run-banner' },
          activeRuns.map((run) => {
            const profStatus = appState.dailyStatus[run.profile];
            const runningOcc =
              profStatus &&
              (profStatus.occurrences || []).find((o) => o.phase === 'running' || o.phase === 'preparing');
            return el(
              'div',
              { class: 'run-row' },
              el(
                'div',
                { class: 'run-info' },
                el('span', { class: 'dot live' }),
                el('strong', { text: run.profile }),
                el('span', { class: 'badge accent', text: run.scheme }),
                run.currentTask ? el('span', { class: 'badge ok', text: run.currentTask }) : null,
                el('span', { class: 'card-sub mono', text: `MuMu ${run.emulator} · 已运行 ${fmtDuration(run.startedAt)}` }),
              ),
              runningOcc
                ? el(
                    'button',
                    {
                      class: 'btn danger sm',
                      type: 'button',
                      onClick: async () => {
                        const ok = await confirmDialog({
                          title: `停止 ${run.profile}`,
                          message: '将向执行器发送停止请求并等待当前进程安全退出，已完成的业务回执会保留。',
                          confirmText: '确认停止',
                          danger: true,
                        });
                        if (!ok) return;
                        try {
                          await call('daily.stop', {
                            profile: run.profile,
                            occurrence_id: runningOcc.occurrence_id || runningOcc.id,
                          });
                          toast(`已发送停止请求：${run.profile}`, 'warn');
                          await appState.refreshAll();
                        } catch (err) {
                          toast(err.message, 'err');
                        }
                      },
                    },
                    icon('stop', 13),
                    '停止',
                  )
                : null,
            );
          }),
        ),
      );
    }

    // 3b. Live Execution Queue Panel (grouped by emulator, in exact scheduler dispatch order)
    const queueGroups = ((appState.liveQueue && appState.liveQueue.emulators) || []).filter(
      (g) => (g.queued && g.queued.length > 0) || (g.running && g.running.length > 0),
    );
    const totalQueued = queueGroups.reduce((acc, g) => acc + ((g.queued && g.queued.length) || 0), 0);
    if (totalQueued > 0) {
      root.appendChild(
        el(
          'div',
          { class: 'queue-banner' },
          el(
            'div',
            { class: 'queue-banner-head' },
            el('span', { text: `实时执行队列（${totalQueued} 项等待中）` }),
            el('span', { class: 'card-sub', text: '按调度器真实出队顺序展示，可直接调序、切换可让位或取消' }),
          ),
          queueGroups.map((group) => {
            const queued = group.queued || [];
            if (queued.length === 0) return null;
            const batchCounts = {};
            queued.forEach((item) => {
              if (item.batch_id) batchCounts[item.batch_id] = (batchCounts[item.batch_id] || 0) + 1;
            });
            const seenBatchCancel = new Set();
            return el(
              'div',
              { class: 'list' },
              el(
                'div',
                { class: 'card-sub mono', text: `MuMu ${group.emulator} · ${queued.length} 项排队` },
              ),
              queued.map((item, idx) => {
                const meta = phaseMeta(item.phase);
                const sourceLabel = item.batch_id ? '整批' : item.source === 'temporary' ? '手动' : '定时';
                const showBatchCancel =
                  item.batch_id && batchCounts[item.batch_id] >= 2 && !seenBatchCancel.has(item.batch_id);
                if (showBatchCancel) seenBatchCancel.add(item.batch_id);
                return el(
                  'div',
                  { class: 'run-row' },
                  el(
                    'div',
                    { class: 'run-info' },
                    el('span', { class: 'badge mono', text: `#${idx + 1}` }),
                    el('span', { class: `badge ${meta.tone}`, text: meta.text }),
                    el('strong', { text: item.profile }),
                    el('span', { class: 'badge accent', text: item.scheme }),
                    el('span', { class: 'badge', text: sourceLabel }),
                    item.preemptible ? el('span', { class: 'badge warn', text: '可让位' }) : null,
                    item.expires_at
                      ? el('span', { class: 'card-sub mono', text: `有效期至 ${fmtShortTime(item.expires_at)}` })
                      : null,
                  ),
                  el(
                    'div',
                    { class: 'btn-group' },
                    idx > 0
                      ? el(
                          'button',
                          {
                            class: 'btn ghost xs',
                            type: 'button',
                            title: '置顶',
                            onClick: async () => {
                              try {
                                await call('queue.reorder', {
                                  occurrence_id: item.occurrence_id,
                                  direction: 'top',
                                });
                                await appState.refreshAll();
                              } catch (err) {
                                toast(err.message, 'err');
                              }
                            },
                          },
                          '置顶',
                        )
                      : null,
                    idx > 0
                      ? el(
                          'button',
                          {
                            class: 'btn ghost xs',
                            type: 'button',
                            title: '上移',
                            onClick: async () => {
                              try {
                                await call('queue.reorder', {
                                  occurrence_id: item.occurrence_id,
                                  direction: 'up',
                                });
                                await appState.refreshAll();
                              } catch (err) {
                                toast(err.message, 'err');
                              }
                            },
                          },
                          '↑',
                        )
                      : null,
                    idx + 1 < queued.length
                      ? el(
                          'button',
                          {
                            class: 'btn ghost xs',
                            type: 'button',
                            title: '下移',
                            onClick: async () => {
                              try {
                                await call('queue.reorder', {
                                  occurrence_id: item.occurrence_id,
                                  direction: 'down',
                                });
                                await appState.refreshAll();
                              } catch (err) {
                                toast(err.message, 'err');
                              }
                            },
                          },
                          '↓',
                        )
                      : null,
                    el(
                      'button',
                      {
                        class: 'btn ghost xs',
                        type: 'button',
                        title: '切换可让位状态',
                        onClick: async () => {
                          try {
                            await call('queue.set_preemptible', {
                              occurrence_id: item.occurrence_id,
                              preemptible: !item.preemptible,
                            });
                            toast(
                              `已设为${!item.preemptible ? '可让位' : '不可让位'}：${item.profile} · ${item.scheme}`,
                              'ok',
                            );
                            await appState.refreshAll();
                          } catch (err) {
                            toast(err.message, 'err');
                          }
                        },
                      },
                      item.preemptible ? '改不可让位' : '改可让位',
                    ),
                    item.phase === 'retry_waiting'
                      ? el(
                          'button',
                          {
                            class: 'btn xs',
                            type: 'button',
                            onClick: async () => {
                              try {
                                await call('daily.retry_now', {
                                  profile: item.profile,
                                  occurrence_id: item.occurrence_id,
                                });
                                toast(`已提前触发重试：${item.profile}`, 'ok');
                                await appState.refreshAll();
                              } catch (err) {
                                toast(err.message, 'err');
                              }
                            },
                          },
                          '立即重试',
                        )
                      : null,
                    item.phase === 'pending' && item.revision
                      ? el(
                          'button',
                          {
                            class: 'btn ghost xs',
                            type: 'button',
                            onClick: () =>
                              openPostponeModal(
                                item.profile,
                                item,
                                item.revision,
                                () => appState.refreshAll(),
                              ),
                          },
                          '推迟',
                        )
                      : null,
                    showBatchCancel
                      ? el(
                          'button',
                          {
                            class: 'btn danger xs',
                            type: 'button',
                            onClick: async () => {
                              try {
                                const res = await call('queue.cancel_batch', { batch_id: item.batch_id });
                                toast(`已取消整批队列（共 ${res.cancelled || 0} 项）`, 'warn');
                                await appState.refreshAll();
                              } catch (err) {
                                toast(err.message, 'err');
                              }
                            },
                          },
                          '取消整批',
                        )
                      : null,
                    el(
                      'button',
                      {
                        class: 'btn danger xs',
                        type: 'button',
                        onClick: async () => {
                          try {
                            await call('daily.stop', {
                              profile: item.profile,
                              occurrence_id: item.occurrence_id,
                            });
                            toast(`已取消排队：${item.profile} · ${item.scheme}`, 'warn');
                            await appState.refreshAll();
                          } catch (err) {
                            toast(err.message, 'err');
                          }
                        },
                      },
                      '取消',
                    ),
                  ),
                );
              }),
            );
          }),
        ),
      );
    }

    // 3c. Daily 00:00 Skland Check-in Strip
    const checkin = appState.sklandCheckin;
    if (checkin && Array.isArray(checkin.accounts) && checkin.accounts.length > 0) {
      const ckStatusMeta = (st) => {
        if (st === 'checked_in') return { text: '已签到', tone: 'ok' };
        if (st === 'already_checked_in') return { text: '今日已签', tone: 'ok' };
        if (st === 'failed') return { text: '签到失败', tone: 'err' };
        if (st === 'no_auth') return { text: '未认证', tone: '' };
        return { text: '待签到', tone: 'warn' };
      };
      root.appendChild(
        el(
          'div',
          { class: 'queue-banner' },
          el(
            'div',
            { class: 'queue-banner-head' },
            el(
              'div',
              { class: 'btn-group' },
              el('span', { text: `森空岛每日签到（${checkin.day || ''}）` }),
              el(
                'label',
                { class: 'toggle' },
                el('input', {
                  type: 'checkbox',
                  checked: Boolean(checkin.enabled),
                  onChange: async (ev) => {
                    try {
                      await call('skland.checkin.set', { enabled: ev.target.checked });
                      toast(ev.target.checked ? '已开启每日 0:00 自动森空岛签到' : '已关闭自动森空岛签到', 'ok');
                      await appState.refreshAll();
                    } catch (err) {
                      toast(err.message, 'err');
                    }
                  },
                }),
                el('span', { class: 'card-sub', text: '每日 0:00 自动签到' }),
              ),
            ),
            el(
              'button',
              {
                class: 'btn xs',
                type: 'button',
                onClick: async () => {
                  try {
                    const res = await call('skland.checkin.run', {});
                    const n = (res && res.started && res.started.length) || 0;
                    toast(n > 0 ? `已触发 ${n} 个账号森空岛签到` : '没有可签到的账号', 'ok');
                    await appState.refreshAll();
                  } catch (err) {
                    toast(err.message, 'err');
                  }
                },
              },
              '立即全部签到',
            ),
          ),
          el(
            'div',
            { class: 'chips' },
            checkin.accounts.map((acc) => {
              const meta = ckStatusMeta(acc.status);
              const awardText =
                acc.awards && acc.awards.length > 0
                  ? ` · ${acc.awards.map((a) => `${a.name}×${a.count}`).join('、')}`
                  : '';
              const ef = acc.endfield;
              const efSuffix =
                ef && ef.status === 'checked_in'
                  ? ' / 终末地已签'
                  : ef && ef.status === 'already_checked_in'
                    ? ' / 终末地已签'
                    : ef && ef.status === 'failed'
                      ? ' / 终末地失败'
                      : '';
              const efTip =
                ef && ef.status === 'no_account'
                  ? '（无终末地角色）'
                  : ef && ef.status === 'failed'
                    ? `（${ef.error || '终末地签到失败'}）`
                    : ef && ef.awards && ef.awards.length > 0
                      ? `（终末地：${ef.awards.map((a) => `${a.name}×${a.count}`).join('、')}）`
                      : '';
              const titleText = acc.error
                ? `失败原因：${acc.error}`
                : `${acc.profile}：${meta.text}${awardText}${efTip}`;
              return el(
                'span',
                { class: `badge ${meta.tone}`, title: titleText },
                `${acc.profile} · ${meta.text}${awardText}${efSuffix}`,
                acc.auth_configured && acc.status === 'failed'
                  ? el(
                      'button',
                      {
                        class: 'btn ghost xs',
                        type: 'button',
                        style: 'margin-left:4px;padding:0 4px',
                        onClick: async () => {
                          try {
                            await call('skland.checkin.run', { profile: acc.profile });
                            toast(`已重试 ${acc.profile} 森空岛签到`, 'ok');
                          } catch (err) {
                            toast(err.message, 'err');
                          }
                        },
                      },
                      '重试',
                    )
                  : null,
              );
            }),
          ),
        ),
      );
    }

    // 3d. Daily 00:00 ArkGacha Upload Strip
    const arkgacha = appState.arkgachaStatus;
    if (arkgacha && Array.isArray(arkgacha.accounts) && arkgacha.accounts.length > 0) {
      const agStatusMeta = (st) => {
        if (st === 'uploaded') return { text: '已上传', tone: 'ok' };
        if (st === 'failed') return { text: '上传失败', tone: 'err' };
        if (st === 'no_auth') return { text: '未认证', tone: '' };
        return { text: '待上传', tone: 'warn' };
      };
      root.appendChild(
        el(
          'div',
          { class: 'queue-banner' },
          el(
            'div',
            { class: 'queue-banner-head' },
            el(
              'div',
              { class: 'btn-group' },
              el('span', { text: `寻访记录上传 · ArkGacha / EndGacha（${arkgacha.day || ''}）` }),
              el(
                'label',
                { class: 'toggle' },
                el('input', {
                  type: 'checkbox',
                  checked: Boolean(arkgacha.enabled),
                  onChange: async (ev) => {
                    try {
                      await call('arkgacha.upload.set', { enabled: ev.target.checked });
                      toast(ev.target.checked ? '已开启每日 0:00 自动上传 ArkGacha' : '已关闭自动上传 ArkGacha', 'ok');
                      await appState.refreshAll();
                    } catch (err) {
                      toast(err.message, 'err');
                    }
                  },
                }),
                el('span', { class: 'card-sub', text: '每日 0:00 自动上传' }),
              ),
            ),
            el(
              'button',
              {
                class: 'btn xs',
                type: 'button',
                onClick: async () => {
                  try {
                    const res = await call('arkgacha.upload.run', {});
                    const n = (res && res.started && res.started.length) || 0;
                    toast(n > 0 ? `已触发 ${n} 个账号上传 ArkGacha` : '没有可上传的账号', 'ok');
                    await appState.refreshAll();
                  } catch (err) {
                    toast(err.message, 'err');
                  }
                },
              },
              '立即全部上传',
            ),
          ),
          el(
            'div',
            { class: 'chips' },
            arkgacha.accounts.map((acc) => {
              const meta = agStatusMeta(acc.status);
              const eg = acc.endgacha;
              const egSuffix =
                eg && eg.status === 'uploaded'
                  ? ' / 终末地已传'
                  : eg && eg.status === 'failed'
                    ? ' / 终末地失败'
                    : '';
              const egTip =
                eg && eg.status === 'no_account'
                  ? '；无终末地角色'
                  : eg && eg.status === 'uploaded' && eg.queue_id
                    ? `；EndGacha queueId=${eg.queue_id}`
                    : eg && eg.status === 'failed'
                      ? `；${eg.error || 'EndGacha 上传失败'}`
                      : '';
              const titleText = acc.error
                ? `失败原因：${acc.error}`
                : acc.queue_id
                  ? `${acc.profile}：${meta.text}（ArkGacha queueId=${acc.queue_id}${egTip}）`
                  : `${acc.profile}：${meta.text}${egTip}`;
              return el(
                'span',
                { class: `badge ${meta.tone}`, title: titleText },
                `${acc.profile} · ${meta.text}${egSuffix}`,
                acc.auth_configured && acc.status === 'failed'
                  ? el(
                      'button',
                      {
                        class: 'btn ghost xs',
                        type: 'button',
                        style: 'margin-left:4px;padding:0 4px',
                        onClick: async () => {
                          try {
                            await call('arkgacha.upload.run', { profile: acc.profile });
                            toast(`已重试 ${acc.profile} 上传寻访记录`, 'ok');
                          } catch (err) {
                            toast(err.message, 'err');
                          }
                        },
                      },
                      '重试',
                    )
                  : null,
              );
            }),
          ),
        ),
      );
    }

    // 4. Account Control Deck
    root.appendChild(
      el(
        'div',
        { class: 'section-bar' },
        el('h2', { class: 'section-title', text: `账号控制面板 (${profiles.length})` }),
        el(
          'div',
          { class: 'btn-group' },
          el(
            'button',
            {
              class: 'btn primary sm',
              type: 'button',
              onClick: () => openDispatchDrawer(appState, { mode: 'run' }),
            },
            icon('bolt', 14),
            '临时调度 / 覆盖 / 衔接',
          ),
        ),
      ),
    );

    if (profiles.length === 0) {
      root.appendChild(
        el(
          'div',
          { class: 'empty' },
          '还没有账号档案。前往「账号与方案」创建一个账号即可开始调度。',
        ),
      );
    } else {
      const grid = el('div', { class: 'grid-auto' });
      profiles.forEach((prof) => {
        const dStatus = appState.dailyStatus[prof.name] || {};
        const dNext = appState.dailyNext[prof.name] || {};
        const orundum = appState.orundum[prof.name] || {};
        const paused = Boolean(dStatus.paused);
        const activeOccs = dStatus.occurrences || [];
        const nextOcc = (dNext.occurrences || [])[0] || null;
        const retryOcc = activeOccs.find((o) => o.phase === 'retry_waiting');
        const liveOcc = activeOccs.find((o) => o.phase === 'running' || o.phase === 'preparing' || o.phase === 'queued');

        const card = el('div', { class: `account-card ${prof.enabled ? '' : 'disabled'}` });

        // Header
        card.appendChild(
          el(
            'div',
            { class: 'account-head' },
            el(
              'div',
              null,
              el(
                'div',
                { class: 'account-name' },
                prof.name,
                paused ? el('span', { class: 'badge warn', text: '已暂停周期' }) : null,
                !prof.enabled ? el('span', { class: 'badge', text: '已禁用' }) : null,
                liveOcc ? el('span', { class: `badge ${phaseMeta(liveOcc.phase).tone}`, text: phaseMeta(liveOcc.phase).text }) : null,
              ),
              el('div', {
                class: 'account-meta mono',
                text: `${prof.characterName || '未绑定角色'} · ${prof.emulatorName || '默认模拟器'} · ${prof.client || 'Official'}`,
              }),
            ),
            el(
              'div',
              { class: 'chips' },
              el('span', {
                class: `badge ${prof.savedAuthPath ? 'ok' : 'warn'}`,
                text: prof.savedAuthPath ? '森空岛已认证' : '未认证',
              }),
            ),
          ),
        );

        // Next schedule + Orundum box
        const box = el('div', { class: 'account-box' });
        const upcomingList = dNext.upcoming || [];
        const nextUpcoming = upcomingList[0] || null;
        if (nextOcc && (!nextUpcoming || nextOcc.due_at <= nextUpcoming.due_at)) {
          box.appendChild(
            el(
              'div',
              { class: 'kv-row' },
              el(
                'div',
                null,
                el('span', { class: 'kv-label', text: '下次排期 ' }),
                el('strong', { class: 'mono', text: `${fmtShortTime(nextOcc.due_at)}` }),
                el('span', { class: 'card-sub', text: ` (${fmtRelative(nextOcc.due_at)} · ${nextOcc.schedule_id})` }),
              ),
              el(
                'div',
                { class: 'btn-group' },
                el(
                  'button',
                  {
                    class: 'btn xs',
                    type: 'button',
                    onClick: async () => {
                      const ok = await confirmDialog({
                        title: `跳过下次日程 · ${prof.name}`,
                        message: `确定仅跳过 ${fmtShortTime(nextOcc.due_at)} 的「${nextOcc.schedule_id}」吗？`,
                        confirmText: '跳过一次',
                      });
                      if (!ok) return;
                      try {
                        await call('daily.skip', {
                          profile: prof.name,
                          idempotency_key: makeId('skip'),
                          occurrence_id: nextOcc.occurrence_id || nextOcc.id,
                          expected_revision: dNext.revision || summary.revision,
                          expected_state_version: nextOcc.state_version ?? 0,
                        });
                        toast(`已跳过 ${prof.name} 的下次日程`, 'ok');
                        await appState.refreshAll();
                      } catch (err) {
                        toast(err.message, 'err');
                      }
                    },
                  },
                  '跳过',
                ),
                el(
                  'button',
                  {
                    class: 'btn xs',
                    type: 'button',
                    onClick: () =>
                      openPostponeModal(prof.name, nextOcc, dNext.revision || summary.revision, () =>
                        appState.refreshAll(),
                      ),
                  },
                  '推迟',
                ),
              ),
            ),
          );
        } else if (nextUpcoming) {
          const previewTip = upcomingList
            .slice(0, 4)
            .map(
              (u) =>
                `${fmtShortTime(u.due_at)} · ${u.scheme || u.schedule_id}${
                  u.kind === 'queue' && u.total_members > 1 ? ` (队列 #${u.position}/${u.total_members})` : ''
                }`,
            )
            .join('\n');
          box.appendChild(
            el(
              'div',
              { class: 'kv-row', title: previewTip },
              el(
                'div',
                { class: 'btn-group' },
                el('span', { class: 'kv-label', text: '下次排期' }),
                el('strong', { class: 'mono', text: fmtShortTime(nextUpcoming.due_at) }),
                nextUpcoming.scheme
                  ? el('span', { class: 'badge accent', text: nextUpcoming.scheme })
                  : null,
                el('span', {
                  class: 'card-sub',
                  text: `${fmtRelative(nextUpcoming.due_at)}${
                    nextUpcoming.kind === 'queue' && nextUpcoming.total_members > 1
                      ? ` · 队列 #${nextUpcoming.position}/${nextUpcoming.total_members}`
                      : ''
                  }`,
                }),
              ),
              nextUpcoming.queue_id
                ? el('span', { class: 'badge', text: nextUpcoming.queue_id })
                : null,
            ),
          );
        } else {
          box.appendChild(
            el(
              'div',
              { class: 'kv-row' },
              el('span', { class: 'kv-label', text: '下次排期' }),
              el('span', { class: 'card-sub', text: paused ? '周期已暂停' : '暂无待触发周期日程' }),
            ),
          );
        }

        // Retry waiting bar if applicable
        if (retryOcc) {
          box.appendChild(
            el(
              'div',
              { class: 'kv-row' },
              el(
                'span',
                { class: 'badge warn', text: `等待重试 · ${fmtShortTime(retryOcc.due_at)}` },
              ),
              el(
                'button',
                {
                  class: 'btn primary xs',
                  type: 'button',
                  onClick: async () => {
                    try {
                      await call('daily.retry_now', {
                        profile: prof.name,
                        idempotency_key: makeId('retry'),
                        occurrence_id: retryOcc.occurrence_id || retryOcc.id,
                        attempt_id: retryOcc.attempt_id,
                      });
                      toast(`已提前触发重试：${prof.name}`, 'ok');
                      await appState.refreshAll();
                    } catch (err) {
                      toast(err.message, 'err');
                    }
                  },
                },
                '立即重试',
              ),
            ),
          );
        }

        // Orundum intent + Pause toggle row
        const orundumState = orundum.state || 'idle';
        box.appendChild(
          el(
            'div',
            { class: 'kv-row' },
            el(
              'div',
              { class: 'btn-group' },
              el('span', { class: 'kv-label', text: '搓玉意图' }),
              el('span', {
                class: `badge ${orundumState === 'pending' || orundumState === 'applying' ? 'violet' : ''}`,
                text: orundumState === 'idle' ? '空闲' : orundumState,
              }),
              orundumState === 'idle'
                ? el(
                    'button',
                    {
                      class: 'btn xs',
                      type: 'button',
                      disabled: !prof.enabled,
                      onClick: async () => {
                        try {
                          await call('infrast.orundum.request', {
                            profile: prof.name,
                            idempotency_key: makeId('orundum'),
                          });
                          toast(`已登记 ${prof.name} 搓玉切换意图`, 'ok');
                          await appState.refreshAll();
                        } catch (err) {
                          toast(err.message, 'err');
                        }
                      },
                    },
                    '登记搓玉',
                  )
                : null,
            ),
            el(
              'button',
              {
                class: 'btn ghost xs',
                type: 'button',
                disabled: !prof.enabled,
                onClick: async () => {
                  try {
                    await call('daily.pause', {
                      profile: prof.name,
                      idempotency_key: makeId('pause'),
                      paused: !paused,
                    });
                    toast(paused ? `已恢复 ${prof.name} 周期日程` : `已暂停 ${prof.name} 周期日程`, 'ok');
                    await appState.refreshAll();
                  } catch (err) {
                    toast(err.message, 'err');
                  }
                },
              },
              paused ? '恢复周期' : '暂停周期',
            ),
          ),
        );
        card.appendChild(box);

        // Quick Launch Action Bar
        const actions = el('div', { class: 'account-actions' });
        (prof.schemes || []).slice(0, 3).forEach((s) => {
          actions.appendChild(
            el(
              'button',
              {
                class: 'btn sm',
                type: 'button',
                disabled: !prof.enabled,
                onClick: async () => {
                  const busy = findBusyEmulatorRun(appState, prof.emulatorName);
                  try {
                    const now = Math.floor(Date.now() / 1000);
                    await call('daily.run', {
                      profile: prof.name,
                      idempotency_key: makeId('quick-run'),
                      schedule_id: s.id,
                      expires_at: now + 4 * 3600,
                    });
                    if (busy && !busy.preemptible) {
                      toast(
                        `已加入排队队列：${prof.name} · ${s.id}（模拟器 ${busy.emulator} 正被 ${busy.profile} 占用，将在其结束后执行）`,
                        'warn',
                      );
                    } else {
                      toast(`已提交 ${prof.name} · ${s.id}`, 'ok');
                    }
                    await appState.refreshAll();
                  } catch (err) {
                    toast(err.message, 'err');
                  }
                },
              },
              icon('play', 12),
              s.id,
            ),
          );
        });
        actions.appendChild(
          el(
            'button',
            {
              class: 'btn sm',
              type: 'button',
              disabled: !prof.enabled,
              onClick: () =>
                openDispatchDrawer(appState, {
                  mode: 'run',
                  profile: prof.name,
                  inlineId: '活动推关',
                  inlineTasks: ['clearance'],
                  preemptible: true,
                }),
            },
            '推关',
          ),
        );
        actions.appendChild(
          el(
            'button',
            {
              class: 'btn ghost sm',
              type: 'button',
              disabled: !prof.enabled,
              onClick: () => openDispatchDrawer(appState, { mode: 'run', profile: prof.name }),
            },
            '更多调度…',
          ),
        );
        card.appendChild(actions);

        grid.appendChild(card);
      });
      root.appendChild(grid);
    }

    // 5. Active Composable Rules (Overrides & Follow-ups)
    const rulesGrid = el('div', { class: 'grid-2' });

    // Overrides card
    const ovCard = el(
      'div',
      { class: 'card' },
      el(
        'div',
        { class: 'card-head' },
        el('h3', { class: 'card-title' }, icon('sliders', 15), `生效中的单次覆盖 (${overrides.length})`),
        el(
          'button',
          {
            class: 'btn sm',
            type: 'button',
            onClick: () => openDispatchDrawer(appState, { mode: 'override' }),
          },
          icon('plus', 13),
          '新增覆盖',
        ),
      ),
    );
    if (overrides.length === 0) {
      ovCard.appendChild(el('div', { class: 'empty', text: '暂无单次日程覆盖' }));
    } else {
      ovCard.appendChild(
        el(
          'div',
          { class: 'list' },
          overrides.map((ov) =>
            el(
              'div',
              { class: 'list-item' },
              el(
                'div',
                null,
                el(
                  'div',
                  { class: 'chips' },
                  el('span', { class: 'badge accent', text: ov.schedule_id }),
                  ov.profile ? el('span', { class: 'badge', text: ov.profile }) : el('span', { class: 'badge', text: '整批' }),
                  ov.scheme ? el('span', { class: 'badge violet', text: `方案 → ${ov.scheme}` }) : null,
                  ov.tasks ? el('span', { class: 'badge ok', text: ov.tasks.map(taskShort).join(' → ') }) : null,
                ),
                ov.expires_at
                  ? el('div', { class: 'card-sub mono', text: `有效至 ${fmtShortTime(ov.expires_at)}` })
                  : null,
              ),
              el(
                'button',
                {
                  class: 'btn danger xs',
                  type: 'button',
                  onClick: async () => {
                    try {
                      await call('daily.override.clear', { override_id: ov.override_id });
                      toast(`已撤销覆盖 ${ov.override_id}`, 'ok');
                      await appState.refreshAll();
                    } catch (err) {
                      toast(err.message, 'err');
                    }
                  },
                },
                '撤销',
              ),
            ),
          ),
        ),
      );
    }

    // Followups card
    const fuCard = el(
      'div',
      { class: 'card' },
      el(
        'div',
        { class: 'card-head' },
        el('h3', { class: 'card-title' }, icon('link', 15), `等待触发的后置衔接 (${followups.length})`),
        el(
          'button',
          {
            class: 'btn sm',
            type: 'button',
            onClick: () => openDispatchDrawer(appState, { mode: 'run', useAfter: true }),
          },
          icon('plus', 13),
          '新增衔接',
        ),
      ),
    );
    if (followups.length === 0) {
      fuCard.appendChild(el('div', { class: 'empty', text: '暂无等待中的后置衔接任务' }));
    } else {
      fuCard.appendChild(
        el(
          'div',
          { class: 'list' },
          followups.map((fu) => {
            const id = fu.followup_id || fu.operation_id;
            const after = fu.after || {};
            return el(
              'div',
              { class: 'list-item' },
              el(
                'div',
                null,
                el(
                  'div',
                  { class: 'chips' },
                  fu.profile ? el('span', { class: 'badge accent', text: fu.profile }) : null,
                  after.schedule_id ? el('span', { class: 'badge', text: `接在 ${after.schedule_id} 后` }) : null,
                  el('span', { class: 'badge violet', text: fu.condition || after.condition || 'completed' }),
                ),
                el('div', {
                  class: 'card-sub mono',
                  text: fu.summary || `${id}${fu.expires_at ? ` · 截止 ${fmtShortTime(fu.expires_at)}` : ''}`,
                }),
              ),
              el(
                'button',
                {
                  class: 'btn danger xs',
                  type: 'button',
                  onClick: async () => {
                    try {
                      await call('daily.followup.cancel', { followup_id: id });
                      toast('已取消后置衔接任务', 'ok');
                      await appState.refreshAll();
                    } catch (err) {
                      toast(err.message, 'err');
                    }
                  },
                },
                '取消',
              ),
            );
          }),
        ),
      );
    }

    rulesGrid.appendChild(ovCard);
    rulesGrid.appendChild(fuCard);
    root.appendChild(rulesGrid);

    return root;
  }


  window.PlannerViewsDashboard = {
    renderDashboard,
    openDispatchDrawer,
  };
})();
