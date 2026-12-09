(() => {
  'use strict';

  const SVG_NS = 'http://www.w3.org/2000/svg';

  const ICONS = {
    dashboard: 'M3 13h8V3H3v10zm0 8h8v-6H3v6zm10 0h8V11h-8v10zm0-18v6h8V3h-8z',
    calendar: 'M7 2v2H5a2 2 0 0 0-2 2v14a2 2 0 0 0 2 2h14a2 2 0 0 0 2-2V6a2 2 0 0 0-2-2h-2V2h-2v2H9V2H7zm12 8H5v10h14V10z',
    users: 'M16 11c1.66 0 2.99-1.34 2.99-3S17.66 5 16 5s-3 1.34-3 3 1.34 3 3 3zm-8 0c1.66 0 2.99-1.34 2.99-3S9.66 5 8 5 5 6.34 5 8s1.34 3 3 3zm0 2c-2.33 0-7 1.17-7 3.5V19h14v-2.5c0-2.33-4.67-3.5-7-3.5zm8 0c-.29 0-.62.02-.97.05 1.16.84 1.97 1.97 1.97 3.45V19h6v-2.5c0-2.33-4.67-3.5-7-3.5z',
    terminal: 'M4 5h16a2 2 0 0 1 2 2v10a2 2 0 0 1-2 2H4a2 2 0 0 1-2-2V7a2 2 0 0 1 2-2zm2.5 4.5L10 13l-3.5 3.5 1.4 1.4L12.8 13 7.9 8.1 6.5 9.5zM13 15h5v2h-5v-2z',
    play: 'M8 5v14l11-7z',
    stop: 'M6 6h12v12H6z',
    bolt: 'M13 2L3 14h7l-1 8 10-12h-7l1-8z',
    refresh: 'M17.65 6.35A7.95 7.95 0 0 0 12 4a8 8 0 1 0 7.75 10h-2.1A6 6 0 1 1 12 6c1.66 0 3.14.69 4.22 1.78L13 11h7V4l-2.35 2.35z',
    sun: 'M12 7a5 5 0 1 0 0 10 5 5 0 0 0 0-10zm0-5h-1v3h2V2h-1zm0 17h-1v3h2v-3h-1zM2 11v2h3v-2H2zm17 0v2h3v-2h-3z',
    moon: 'M12 3a9 9 0 1 0 9 9c0-.46-.04-.92-.1-1.36a5.39 5.39 0 0 1-4.4 2.26 5.4 5.4 0 0 1-5.4-5.4c0-1.81.89-3.42 2.26-4.4-.44-.06-.9-.1-1.36-.1z',
    plus: 'M11 5h2v6h6v2h-6v6h-2v-6H5v-2h6V5z',
    close: 'M18.3 5.71L12 12l6.3 6.29-1.41 1.42L10.59 13.4 4.29 19.71 2.88 18.29 9.17 12 2.88 5.71 4.29 4.29l6.3 6.3 6.29-6.3z',
    sliders: 'M4 6h16v2H4V6zm2 5h12v2H6v-2zm3 5h6v2H9v-2z',
    link: 'M3.9 12a5 5 0 0 1 5-5h3v2h-3a3 3 0 0 0 0 6h3v2h-3a5 5 0 0 1-5-5zm6.1 1h4v-2h-4v2zm5.1-6h-3v2h3a3 3 0 0 1 0 6h-3v2h3a5 5 0 0 0 0-10z',
  };

  function icon(name, size = 16) {
    const svg = document.createElementNS(SVG_NS, 'svg');
    svg.setAttribute('width', String(size));
    svg.setAttribute('height', String(size));
    svg.setAttribute('viewBox', '0 0 24 24');
    svg.setAttribute('fill', 'currentColor');
    svg.setAttribute('aria-hidden', 'true');
    const path = document.createElementNS(SVG_NS, 'path');
    path.setAttribute('d', ICONS[name] || ICONS.bolt);
    svg.appendChild(path);
    return svg;
  }

  function el(tag, attrs = null, ...children) {
    const node = document.createElement(tag);
    if (attrs) {
      for (const [key, val] of Object.entries(attrs)) {
        if (val == null || val === false) continue;
        if (key === 'className' || key === 'class') {
          node.className = val;
        } else if (key === 'text') {
          node.textContent = String(val);
        } else if (key === 'dataset' && typeof val === 'object') {
          for (const [dk, dv] of Object.entries(val)) {
            if (dv != null) node.dataset[dk] = String(dv);
          }
        } else if (key.startsWith('on') && typeof val === 'function') {
          node.addEventListener(key.slice(2).toLowerCase(), val);
        } else if (key === 'checked' || key === 'disabled' || key === 'selected' || key === 'open') {
          node[key] = Boolean(val);
        } else if (key === 'value') {
          node.value = String(val);
        } else {
          node.setAttribute(key, String(val));
        }
      }
    }
    const append = (item) => {
      if (item == null || item === false) return;
      if (Array.isArray(item)) {
        item.forEach(append);
      } else if (item instanceof Node) {
        node.appendChild(item);
      } else {
        node.appendChild(document.createTextNode(String(item)));
      }
    };
    children.forEach(append);
    return node;
  }

  function clear(node) {
    while (node.firstChild) node.removeChild(node.firstChild);
    return node;
  }

  function toast(message, tone = 'info', durationMs = 3600) {
    const host = document.getElementById('toast-host');
    if (!host) return;
    const item = el(
      'div',
      { class: `toast ${tone}` },
      el('span', { text: message }),
      el(
        'button',
        {
          class: 'btn ghost xs',
          type: 'button',
          onClick: () => item.remove(),
        },
        icon('close', 13),
      ),
    );
    host.appendChild(item);
    window.setTimeout(() => {
      if (item.parentNode) item.remove();
    }, durationMs);
  }

  function closeDrawer() {
    const host = document.getElementById('drawer-host');
    if (!host) return;
    host.classList.remove('open');
    host.setAttribute('aria-hidden', 'true');
    clear(host);
  }

  function openDrawer({ title, subtitle, body, footer }) {
    const host = document.getElementById('drawer-host');
    if (!host) return;
    clear(host);
    const panel = el(
      'div',
      { class: 'drawer', role: 'dialog', 'aria-label': title },
      el(
        'div',
        { class: 'overlay-head' },
        el(
          'div',
          null,
          el('h3', { class: 'overlay-title', text: title }),
          subtitle ? el('div', { class: 'card-sub', text: subtitle }) : null,
        ),
        el('button', { class: 'btn ghost sm', type: 'button', onClick: closeDrawer }, icon('close', 16)),
      ),
      el('div', { class: 'overlay-body' }, body),
      footer ? el('div', { class: 'overlay-foot' }, footer) : null,
    );
    host.onclick = (ev) => {
      if (ev.target === host) closeDrawer();
    };
    host.appendChild(panel);
    host.classList.add('open');
    host.setAttribute('aria-hidden', 'false');
  }

  function closeModal() {
    const host = document.getElementById('modal-host');
    if (!host) return;
    host.classList.remove('open');
    host.setAttribute('aria-hidden', 'true');
    clear(host);
  }

  function openModal({ title, body, footer }) {
    const host = document.getElementById('modal-host');
    if (!host) return;
    clear(host);
    const box = el(
      'div',
      { class: 'modal', role: 'dialog', 'aria-label': title },
      el(
        'div',
        { class: 'overlay-head' },
        el('h3', { class: 'overlay-title', text: title }),
        el('button', { class: 'btn ghost sm', type: 'button', onClick: closeModal }, icon('close', 16)),
      ),
      el('div', { class: 'overlay-body' }, body),
      footer ? el('div', { class: 'overlay-foot' }, footer) : null,
    );
    host.onclick = (ev) => {
      if (ev.target === host) closeModal();
    };
    host.appendChild(box);
    host.classList.add('open');
    host.setAttribute('aria-hidden', 'false');
  }

  function confirmDialog({ title, message, confirmText = '确认', danger = false }) {
    return new Promise((resolve) => {
      const done = (ok) => {
        closeModal();
        resolve(ok);
      };
      openModal({
        title,
        body: el('p', { class: 'm-0', text: message }),
        footer: [
          el('button', { class: 'btn', type: 'button', onClick: () => done(false) }, '取消'),
          el(
            'button',
            { class: `btn ${danger ? 'danger' : 'primary'}`, type: 'button', onClick: () => done(true) },
            confirmText,
          ),
        ],
      });
    });
  }

  // Visual Task Sequence Picker (cleanly distinguishes routine vs explicit on-demand modes)
  function taskPicker(initialTasks, onChange) {
    const { ROUTINE_TASKS, SPECIAL_TASKS, taskShort } = window.PlannerSchema;
    let selected = Array.isArray(initialTasks) ? [...initialTasks] : [];
    const wrap = el('div', { class: 'picker-group' });

    const render = () => {
      clear(wrap);
      const toggleTask = (id) => {
        if (selected.includes(id)) {
          selected = selected.filter((t) => t !== id);
        } else {
          selected = [...selected, id];
        }
        onChange([...selected]);
        render();
      };
      const move = (idx, delta) => {
        const next = idx + delta;
        if (next < 0 || next >= selected.length) return;
        const copy = [...selected];
        [copy[idx], copy[next]] = [copy[next], copy[idx]];
        selected = copy;
        onChange([...selected]);
        render();
      };

      wrap.appendChild(
        el(
          'div',
          { class: 'picker-group' },
          el('div', { class: 'picker-group-label', text: '常规日常' }),
          el(
            'div',
            { class: 'chips' },
            ROUTINE_TASKS.map((t) =>
              el(
                'button',
                {
                  type: 'button',
                  class: `task-chip ${selected.includes(t.id) ? 'selected' : ''}`,
                  onClick: () => toggleTask(t.id),
                },
                t.label,
              ),
            ),
          ),
        ),
      );

      wrap.appendChild(
        el(
          'div',
          { class: 'picker-group' },
          el('div', { class: 'picker-group-label', text: '按需专项（显式调用）' }),
          el(
            'div',
            { class: 'chips' },
            SPECIAL_TASKS.map((t) =>
              el(
                'button',
                {
                  type: 'button',
                  class: `task-chip special ${selected.includes(t.id) ? 'selected' : ''}`,
                  onClick: () => toggleTask(t.id),
                },
                t.label,
              ),
            ),
          ),
        ),
      );

      const seq = el('div', { class: 'selected-seq' });
      if (selected.length === 0) {
        seq.appendChild(el('span', { class: 'card-sub', text: '点击上方任务标签按顺序编排…' }));
      } else {
        selected.forEach((id, idx) => {
          seq.appendChild(
            el(
              'span',
              { class: 'seq-pill' },
              `${idx + 1}. ${taskShort(id)}`,
              idx > 0
                ? el('button', { type: 'button', title: '前移', onClick: () => move(idx, -1) }, '‹')
                : null,
              idx < selected.length - 1
                ? el('button', { type: 'button', title: '后移', onClick: () => move(idx, 1) }, '›')
                : null,
              el('button', { type: 'button', title: '移除', onClick: () => toggleTask(id) }, '×'),
            ),
          );
        });
      }
      wrap.appendChild(seq);
    };

    render();
    return wrap;
  }

  // Parse a typed policy field value from string input
  function parseFieldValue(type, raw) {
    if (type === 'bool') return Boolean(raw);
    if (type === 'number') {
      const s = String(raw).trim();
      if (s === '') return undefined;
      const n = Number(s);
      if (!Number.isFinite(n) || !Number.isInteger(n) || n < 0) {
        throw new Error('请输入非负整数');
      }
      return n;
    }
    if (type === 'index') {
      const s = String(raw).trim();
      if (s === '') return undefined;
      if (s === 'auto') return 'auto';
      const n = Number(s);
      if (!Number.isInteger(n) || n < 0) throw new Error('请输入 auto 或非负整数');
      return n;
    }
    if (type === 'text') {
      const s = String(raw).trim();
      return s === '' ? undefined : s;
    }
    if (type === 'list') {
      const s = String(raw).trim();
      if (s === '') return [];
      const items = s
        .split(/[\n,，]+/)
        .map((x) => x.trim())
        .filter(Boolean);
      const allNumeric = items.every((x) => /^\d+$/.test(x));
      return allNumeric ? items.map(Number) : items;
    }
    if (type === 'chips') {
      const s = String(raw).trim();
      if (s === '') return undefined;
      if (/^\d+$/.test(s)) return Number(s);
      const parsed = JSON.parse(s);
      if (typeof parsed !== 'object' || parsed === null || Array.isArray(parsed)) {
        throw new Error('芯片目标请填整数或 JSON 对象');
      }
      return parsed;
    }
    if (type === 'map') {
      const s = String(raw).trim();
      if (s === '') return {};
      const parsed = JSON.parse(s);
      if (typeof parsed !== 'object' || parsed === null || Array.isArray(parsed)) {
        throw new Error('请输入合法的 JSON 对象');
      }
      return parsed;
    }
    return raw;
  }

  function formatFieldValue(type, val) {
    if (val === undefined || val === null) return '';
    if (type === 'list' && Array.isArray(val)) return val.join(', ');
    if (type === 'map' || (type === 'chips' && typeof val === 'object')) {
      return JSON.stringify(val, null, 2);
    }
    return String(val);
  }

  // Email-style token / chip input: press Space, Enter, or Comma to turn typed text into a pill.
  function tagListInput({
    values,
    inheritedValues,
    numericOnly = false,
    allowDuplicates = false,
    placeholder = '输入后按空格或回车添加…',
    onChange,
  }) {
    const isInherited = values === undefined;
    let items = Array.isArray(values)
      ? [...values]
      : Array.isArray(inheritedValues)
        ? [...inheritedValues]
        : [];
    let own = !isInherited;

    const wrap = el('div', { class: `tag-input-box ${own ? '' : 'is-inherited'}` });
    const pillsHost = el('div', { class: 'tag-pills-host' });
    const inlineInput = el('input', {
      type: 'text',
      class: 'tag-inline-input mono',
      placeholder: items.length === 0 ? placeholder : '继续输入，空格添加…',
    });

    const coerce = (raw) => {
      const s = String(raw).trim();
      if (!s) return null;
      if (numericOnly) {
        if (!/^\d+$/.test(s)) {
          toast(`"${s}" 不是有效的非负整数`, 'err');
          return null;
        }
        return Number(s);
      }
      return s;
    };

    const emit = () => {
      own = true;
      wrap.classList.remove('is-inherited');
      // If all tokens are digits (e.g. Recruit.select / skill_summaries / carbons), keep numeric array.
      const allNumeric = items.length > 0 && items.every((x) => typeof x === 'number' || /^\d+$/.test(String(x)));
      const normalized = allNumeric ? items.map((x) => Number(x)) : items.map((x) => String(x));
      onChange(normalized);
      renderPills();
    };

    const commitTokens = (text) => {
      const parts = String(text)
        .split(/[\s,，\n\r]+/)
        .map((x) => x.trim())
        .filter(Boolean);
      if (parts.length === 0) return false;
      let changed = false;
      for (const part of parts) {
        const val = coerce(part);
        if (val === null) continue;
        if (!allowDuplicates && items.some((x) => String(x) === String(val))) continue;
        items.push(val);
        changed = true;
      }
      if (changed) emit();
      return changed;
    };

    const renderPills = () => {
      clear(pillsHost);
      items.forEach((item, idx) => {
        pillsHost.appendChild(
          el(
            'span',
            { class: `tag-pill mono ${own ? '' : 'inherited'}` },
            el('span', { text: String(item) }),
            el(
              'button',
              {
                type: 'button',
                class: 'tag-pill-remove',
                title: '移除',
                onClick: (ev) => {
                  ev.stopPropagation();
                  items.splice(idx, 1);
                  emit();
                  inlineInput.focus();
                },
              },
              '×',
            ),
          ),
        );
      });
      inlineInput.placeholder =
        items.length === 0
          ? placeholder
          : own
            ? '输入后按空格添加…'
            : '继承中，输入按空格以覆盖…';
    };

    inlineInput.addEventListener('keydown', (ev) => {
      if (ev.key === ' ' || ev.key === 'Enter' || ev.key === ',' || ev.key === '，') {
        if (inlineInput.value.trim() !== '') {
          ev.preventDefault();
          const v = inlineInput.value;
          inlineInput.value = '';
          commitTokens(v);
        } else if (ev.key === ' ' || ev.key === ',' || ev.key === '，') {
          ev.preventDefault();
        }
      } else if (ev.key === 'Backspace' && inlineInput.value === '' && items.length > 0) {
        ev.preventDefault();
        items.pop();
        emit();
      }
    });

    inlineInput.addEventListener('paste', (ev) => {
      const pasted = ev.clipboardData && ev.clipboardData.getData('text');
      if (pasted && /[\s,，\n\r]/.test(pasted)) {
        ev.preventDefault();
        const combined = `${inlineInput.value} ${pasted}`;
        inlineInput.value = '';
        commitTokens(combined);
      }
    });

    inlineInput.addEventListener('blur', () => {
      if (inlineInput.value.trim() !== '') {
        const v = inlineInput.value;
        inlineInput.value = '';
        commitTokens(v);
      }
    });

    wrap.addEventListener('click', (ev) => {
      if (ev.target === wrap || ev.target === pillsHost) {
        inlineInput.focus();
      }
    });

    renderPills();
    wrap.appendChild(pillsHost);
    wrap.appendChild(inlineInput);
    return wrap;
  }

  // Structured Key-Value Map Editor with JSON Mode Toggle (and scalar mode for inventory.chips)
  function kvMapEditor({
    value,
    inheritedValue,
    isChips = false,
    arrayValues = false,
    numericValues = false,
    modeKey = '',
    modeStore = null,
    onChange,
  }) {
    const isInherited = value === undefined;
    const effective = isInherited ? inheritedValue : value;

    const defaultMode = () => {
      if (modeStore && modeKey && modeStore[modeKey]) return modeStore[modeKey];
      if (isChips && (typeof effective === 'number' || effective === undefined)) return 'scalar';
      return 'kv';
    };
    let mode = defaultMode();
    const setMode = (next) => {
      mode = next;
      if (modeStore && modeKey) modeStore[modeKey] = next;
      render();
    };

    const wrap = el('div', { class: 'kv-editor' });
    let currentValue = isInherited ? undefined : JSON.parse(JSON.stringify(value));

    const parseScalarVal = (raw) => {
      const s = String(raw).trim();
      if (s === '+inf' || s === 'inf' || s === '∞') return '+inf';
      if (numericValues && /^\d+$/.test(s)) return Number(s);
      if (!numericValues && isChips && /^\d+$/.test(s)) return Number(s);
      return s;
    };

    const toEntries = (obj) => {
      if (!obj || typeof obj !== 'object' || Array.isArray(obj)) return [];
      return Object.entries(obj).map(([k, v]) => ({ key: k, value: v }));
    };

    const commitEntries = (entries) => {
      const obj = {};
      for (const row of entries) {
        const k = String(row.key || '').trim();
        if (!k) continue;
        obj[k] = row.value;
      }
      currentValue = obj;
      onChange(obj);
    };

    const render = () => {
      clear(wrap);
      const effectiveNow = currentValue !== undefined ? currentValue : inheritedValue;
      const ownNow = currentValue !== undefined;

      const modeBar = el(
        'div',
        { class: 'kv-mode-bar' },
        el(
          'div',
          { class: 'kv-mode-tabs' },
          isChips
            ? el(
                'button',
                {
                  type: 'button',
                  class: `btn xs ${mode === 'scalar' ? 'primary' : 'ghost'}`,
                  onClick: () => setMode('scalar'),
                },
                '统一数字',
              )
            : null,
          el(
            'button',
            {
              type: 'button',
              class: `btn xs ${mode === 'kv' ? 'primary' : 'ghost'}`,
              onClick: () => setMode('kv'),
            },
            '键值对',
          ),
          el(
            'button',
            {
              type: 'button',
              class: `btn xs ${mode === 'json' ? 'primary' : 'ghost'}`,
              onClick: () => setMode('json'),
            },
            'JSON',
          ),
        ),
        !ownNow && effectiveNow !== undefined
          ? el('span', { class: 'card-sub', text: '继承值（编辑任意项即可覆盖）' })
          : null,
      );
      wrap.appendChild(modeBar);

      if (mode === 'scalar' && isChips) {
        const scalarVal = typeof effectiveNow === 'number' ? String(effectiveNow) : '';
        wrap.appendChild(
          el('input', {
            type: 'number',
            min: '0',
            class: 'input mono',
            value: ownNow && typeof currentValue === 'number' ? String(currentValue) : '',
            placeholder: scalarVal ? `继承: ${scalarVal}` : '所有芯片统一目标（如 20）',
            onChange: (ev) => {
              const s = ev.target.value.trim();
              if (s === '') {
                currentValue = undefined;
                onChange(undefined);
                render();
                return;
              }
              const n = Number(s);
              if (!Number.isInteger(n) || n < 0) {
                toast('芯片目标请输入非负整数', 'err');
                return;
              }
              currentValue = n;
              onChange(n);
              render();
            },
          }),
        );
        return;
      }

      if (mode === 'json') {
        const ta = el('textarea', {
          class: 'textarea',
          value: ownNow ? formatFieldValue(isChips ? 'chips' : 'map', currentValue) : '',
          placeholder:
            inheritedValue !== undefined ? `继承:\n${formatFieldValue(isChips ? 'chips' : 'map', inheritedValue)}` : '{}',
          onChange: (ev) => {
            try {
              const v = parseFieldValue(isChips ? 'chips' : 'map', ev.target.value);
              currentValue = v;
              onChange(v);
              render();
            } catch (err) {
              toast(err.message, 'err');
            }
          },
        });
        wrap.appendChild(ta);
        return;
      }

      // Structured KV rows mode
      const entries = toEntries(effectiveNow);
      const isCompact = !arrayValues && !entries.some((e) => Array.isArray(e.value));
      const rowsBox = el('div', {
        class: `kv-rows ${isCompact ? 'compact-grid' : ''} ${ownNow ? '' : 'is-inherited'}`,
      });

      if (entries.length === 0) {
        rowsBox.appendChild(el('div', { class: 'kv-empty', text: '暂无条目，点击下方「添加一行」' }));
      } else {
        entries.forEach((entry, idx) => {
          const isArrVal = arrayValues || Array.isArray(entry.value);
          const keyInput = el('input', {
            type: 'text',
            class: 'input mono kv-key',
            value: entry.key,
            placeholder: '键名',
            onChange: (ev) => {
              entries[idx].key = ev.target.value.trim();
              commitEntries(entries);
              render();
            },
          });

          let valControl;
          if (isArrVal) {
            const arr = Array.isArray(entry.value)
              ? entry.value
              : entry.value !== undefined && entry.value !== ''
                ? [entry.value]
                : [];
            valControl = tagListInput({
              values: ownNow ? arr : undefined,
              inheritedValues: ownNow ? undefined : arr,
              placeholder: '输入值后按空格…',
              onChange: (nextArr) => {
                entries[idx].value = nextArr;
                commitEntries(entries);
              },
            });
            valControl.classList.add('kv-val-tags');
          } else {
            valControl = el('input', {
              type: 'text',
              class: 'input mono kv-val',
              value:
                entry.value === undefined || entry.value === null
                  ? ''
                  : typeof entry.value === 'object'
                    ? JSON.stringify(entry.value)
                    : String(entry.value),
              placeholder: numericValues || isChips ? '数字或 +inf' : '值',
              onChange: (ev) => {
                entries[idx].value = parseScalarVal(ev.target.value);
                commitEntries(entries);
              },
            });
          }

          rowsBox.appendChild(
            el(
              'div',
              { class: 'kv-row' },
              keyInput,
              el('span', { class: 'kv-sep', text: '=' }),
              valControl,
              el(
                'button',
                {
                  type: 'button',
                  class: 'btn ghost xs kv-del',
                  title: '删除此行',
                  onClick: () => {
                    entries.splice(idx, 1);
                    commitEntries(entries);
                    render();
                  },
                },
                '×',
              ),
            ),
          );
        });
      }

      wrap.appendChild(rowsBox);
      wrap.appendChild(
        el(
          'div',
          { class: 'kv-foot' },
          el(
            'button',
            {
              type: 'button',
              class: 'btn xs',
              onClick: () => {
                const nextEntries = toEntries(effectiveNow);
                nextEntries.push({ key: '', value: arrayValues ? [] : numericValues || isChips ? 0 : '' });
                // Render with a new editable row and focus its key input
                clear(rowsBox);
                rowsBox.classList.remove('is-inherited');
                let focusTarget = null;
                nextEntries.forEach((entry, idx) => {
                  const isArrVal = arrayValues || Array.isArray(entry.value);
                  const kInp = el('input', {
                    type: 'text',
                    class: 'input mono kv-key',
                    value: entry.key,
                    placeholder: '键名',
                    onChange: (ev) => {
                      nextEntries[idx].key = ev.target.value.trim();
                      commitEntries(nextEntries);
                    },
                  });
                  if (idx === nextEntries.length - 1) focusTarget = kInp;
                  const vCtrl = isArrVal
                    ? (() => {
                        const t = tagListInput({
                          values: Array.isArray(entry.value) ? entry.value : [],
                          placeholder: '输入值后按空格…',
                          onChange: (arr) => {
                            nextEntries[idx].value = arr;
                            commitEntries(nextEntries);
                          },
                        });
                        t.classList.add('kv-val-tags');
                        return t;
                      })()
                    : el('input', {
                        type: 'text',
                        class: 'input mono kv-val',
                        value: entry.value === undefined || entry.value === null ? '' : String(entry.value),
                        placeholder: numericValues || isChips ? '数字或 +inf' : '值',
                        onChange: (ev) => {
                          nextEntries[idx].value = parseScalarVal(ev.target.value);
                          commitEntries(nextEntries);
                        },
                      });
                  rowsBox.appendChild(
                    el(
                      'div',
                      { class: 'kv-row' },
                      kInp,
                      el('span', { class: 'kv-sep', text: '=' }),
                      vCtrl,
                      el(
                        'button',
                        {
                          type: 'button',
                          class: 'btn ghost xs kv-del',
                          title: '删除此行',
                          onClick: () => {
                            nextEntries.splice(idx, 1);
                            commitEntries(nextEntries);
                            render();
                          },
                        },
                        '×',
                      ),
                    ),
                  );
                });
                if (focusTarget) focusTarget.focus();
              },
            },
            icon('plus', 12),
            '添加一行',
          ),
        ),
      );
    };

    render();
    return wrap;
  }

  // Clean Scoped Policy Editor (shows inherited values cleanly; highlights overrides)
  function policyEditor({ target, defaults, scope = 'override', openState = null, kvModes = null, onChange }) {
    const { policySections, getPath, setPath, deletePath } = window.PlannerSchema;
    const container = el('div', { class: 'list' });
    const localOpen = openState || {};
    const localKvModes = kvModes || {};

    const ARRAY_VAL_MAPS = new Set(['infrast.processing.strategy', 'sss.tool_men']);
    const NUMERIC_VAL_MAPS = new Set(['inventory.materials', 'inventory.chips']);
    const TRIPLET_LABELS = {
      'inventory.skill_summaries': ['卷1', '卷2', '卷3'],
      'inventory.carbons': ['绿碳', '蓝碳', '紫碳'],
    };
    const NUMERIC_LISTS = new Set(['core.Recruit.select', 'core.Recruit.confirm']);

    const render = () => {
      clear(container);
      policySections.forEach(([sectionTitle, fields], sectionIdx) => {
        const flatPaths = fields.flatMap(([p]) => (Array.isArray(p) ? p : [p]));
        const overrideCount = flatPaths.filter((p) => getPath(target, p) !== undefined).length;
        const secKey = `${scope}:${sectionTitle}`;
        const defaultOpen = scope === 'global' ? sectionIdx === 0 : overrideCount > 0;
        const isOpen = secKey in localOpen ? Boolean(localOpen[secKey]) : defaultOpen;

        const details = el('details', {
          class: 'policy-section',
          open: isOpen,
        });
        details.addEventListener('toggle', () => {
          localOpen[secKey] = details.open;
        });

        details.appendChild(
          el(
            'summary',
            null,
            el('span', { text: sectionTitle }),
            overrideCount > 0
              ? el('span', { class: 'badge accent', text: `${overrideCount} 项已配置` })
              : el('span', { class: 'card-sub', text: scope === 'global' ? '全局默认' : '继承上级' }),
          ),
        );

        const body = el('div', { class: 'policy-section-body' });
        fields.forEach(([pathsRaw, label, type]) => {
          const paths = Array.isArray(pathsRaw) ? pathsRaw : [pathsRaw];
          paths.forEach((path) => {
            const ownVal = getPath(target, path);
            const fallbackVal = getPath(defaults, path);
            const isSet = ownVal !== undefined;
            const effective = isSet ? ownVal : fallbackVal;
            const fieldTitle = paths.length > 1 ? `${label} (${path.split('.').pop()})` : label;

            const isWide =
              type === 'map' || type === 'chips' || type === 'list' || Boolean(TRIPLET_LABELS[path]);
            const box = el('div', {
              class: `policy-field ${isWide ? 'wide' : ''} ${isSet && scope !== 'global' ? 'overridden' : ''}`,
            });
            const head = el(
              'div',
              { class: 'field-label' },
              el('span', { text: fieldTitle }),
              isSet && scope !== 'global'
                ? el(
                    'button',
                    {
                      type: 'button',
                      class: 'btn ghost xs',
                      onClick: () => {
                        deletePath(target, path);
                        onChange();
                        render();
                      },
                    },
                    '还原继承',
                  )
                : null,
            );
            box.appendChild(head);

            if (type === 'bool') {
              const input = el('input', {
                type: 'checkbox',
                checked: Boolean(effective),
                onChange: (ev) => {
                  setPath(target, path, ev.target.checked);
                  onChange();
                  render();
                },
              });
              box.appendChild(
                el(
                  'label',
                  { class: 'toggle' },
                  input,
                  el('span', {
                    class: 'card-sub',
                    text: isSet
                      ? effective
                        ? '已启用'
                        : '已关闭'
                      : `继承（${effective ? '启用' : '关闭'}）`,
                  }),
                ),
              );
            } else if (TRIPLET_LABELS[path]) {
              const labels = TRIPLET_LABELS[path];
              const ownArr = Array.isArray(ownVal) ? ownVal : null;
              const fbArr = Array.isArray(fallbackVal) ? fallbackVal : [0, 0, 0];
              const triplet = el(
                'div',
                { class: 'triplet-inputs' },
                labels.map((subLabel, idx) =>
                  el(
                    'label',
                    { class: 'triplet-slot' },
                    el('span', { class: 'triplet-label', text: subLabel }),
                    el('input', {
                      type: 'number',
                      min: '0',
                      class: 'input mono',
                      value: ownArr && ownArr[idx] !== undefined ? String(ownArr[idx]) : '',
                      placeholder: fbArr[idx] !== undefined ? String(fbArr[idx]) : '0',
                      onChange: (ev) => {
                        const next = Array.isArray(getPath(target, path))
                          ? [...getPath(target, path)]
                          : [...fbArr];
                        const s = ev.target.value.trim();
                        const n = s === '' ? 0 : Number(s);
                        if (!Number.isInteger(n) || n < 0) {
                          toast(`${fieldTitle} 请输入非负整数`, 'err');
                          return;
                        }
                        next[idx] = n;
                        setPath(target, path, next);
                        onChange();
                      },
                    }),
                  ),
                ),
              );
              box.appendChild(triplet);
            } else if (type === 'list') {
              box.appendChild(
                tagListInput({
                  values: isSet ? (Array.isArray(ownVal) ? ownVal : []) : undefined,
                  inheritedValues: Array.isArray(fallbackVal) ? fallbackVal : [],
                  numericOnly: NUMERIC_LISTS.has(path),
                  placeholder: '输入项后按空格或回车添加…',
                  onChange: (nextList) => {
                    setPath(target, path, nextList);
                    box.classList.toggle('overridden', scope !== 'global');
                    onChange();
                  },
                }),
              );
            } else if (type === 'map' || type === 'chips') {
              box.appendChild(
                kvMapEditor({
                  value: isSet ? ownVal : undefined,
                  inheritedValue: fallbackVal,
                  isChips: type === 'chips',
                  arrayValues: ARRAY_VAL_MAPS.has(path),
                  numericValues: NUMERIC_VAL_MAPS.has(path),
                  modeKey: `${scope}:${path}`,
                  modeStore: localKvModes,
                  onChange: (nextVal) => {
                    if (nextVal === undefined) deletePath(target, path);
                    else setPath(target, path, nextVal);
                    box.classList.toggle('overridden', nextVal !== undefined && scope !== 'global');
                    onChange();
                  },
                }),
              );
            } else {
              const inp = el('input', {
                class: 'input mono',
                type: 'text',
                value: isSet ? formatFieldValue(type, ownVal) : '',
                placeholder:
                  fallbackVal !== undefined ? `继承: ${formatFieldValue(type, fallbackVal)}` : '未设置',
                onChange: (ev) => {
                  try {
                    const v = parseFieldValue(type, ev.target.value);
                    if (v === undefined) deletePath(target, path);
                    else setPath(target, path, v);
                    box.classList.toggle('overridden', v !== undefined && scope !== 'global');
                    onChange();
                  } catch (err) {
                    toast(`${fieldTitle}: ${err.message}`, 'err');
                  }
                },
              });
              box.appendChild(inp);
            }
            box.appendChild(el('div', { class: 'field-help mono', text: path }));
            body.appendChild(box);
          });
        });
        details.appendChild(body);
        container.appendChild(details);
      });
    };

    render();
    return container;
  }

  window.PlannerUI = {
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
    tagListInput,
    kvMapEditor,
    policyEditor,
  };
})();
