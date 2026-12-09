(() => {
  'use strict';

  const ROUTINE_TASKS = [
    { id: 'infrast', label: '基建换班', short: '基建', group: 'routine' },
    { id: 'fight', label: '刷图理智', short: '刷图', group: 'routine' },
    { id: 'recruit', label: '公开招募', short: '公招', group: 'routine' },
    { id: 'credit', label: '信用商店', short: '信用', group: 'routine' },
    { id: 'rewards', label: '日常领奖', short: '领奖', group: 'routine' },
  ];

  const SPECIAL_TASKS = [
    { id: 'clearance', label: '活动推关 / 补三星', short: '推关', group: 'special' },
    { id: 'sss', label: '保全派驻', short: '保全', group: 'special' },
    { id: 'stronghold_protocol', label: '卫戍协议', short: '卫戍', group: 'special' },
  ];

  const ALL_TASKS = [...ROUTINE_TASKS, ...SPECIAL_TASKS];
  const TASK_MAP = Object.fromEntries(ALL_TASKS.map((t) => [t.id, t]));

  const WEEKDAYS = [
    { id: 1, label: '一' },
    { id: 2, label: '二' },
    { id: 3, label: '三' },
    { id: 4, label: '四' },
    { id: 5, label: '五' },
    { id: 6, label: '六' },
    { id: 7, label: '日' },
  ];

  const PHASE_LABELS = {
    pending: { text: '待触发', tone: '' },
    queued: { text: '排队中', tone: 'accent' },
    preparing: { text: '准备中', tone: 'accent' },
    running: { text: '执行中', tone: 'accent' },
    retry_waiting: { text: '等待重试', tone: 'warn' },
    awaiting_audit: { text: '待核查', tone: 'warn' },
    succeeded: { text: '已完成', tone: 'ok' },
    failed: { text: '失败', tone: 'err' },
    cancelled: { text: '已停止', tone: '' },
    skipped: { text: '已跳过', tone: '' },
    recovery_required: { text: '需恢复', tone: 'err' },
  };

  // Validated by crates/planner-daemon/src/config_view/tests.rs (TOML-compatible array literal).
  const policySections = [
    [
      "库存保持",
      [
        ["inventory.chips", "芯片目标库存（整数或中文名映射）", "chips"],
        ["inventory.purchase_certificates", "红票目标库存", "number"],
        ["inventory.lmd", "龙门币目标库存", "number"],
        ["inventory.skill_summaries", "1/2/3 级技巧概要目标", "list"],
        ["inventory.carbons", "绿/蓝/紫碳块目标", "list"],
        ["inventory.materials", "白/绿/蓝/紫/金材料目标（T1–T5 与单项覆盖，0=不需要，+inf=永不消耗）", "map"],
      ],
    ],
    [
      "刷图与理智",
      [
        ["fight.annihilation", "每周剿灭代理", "bool"],
        ["fight.sss", "自动保全派驻", "bool"],
        ["fight.medicine", "理智药使用上限", "number"],
        ["fight.originium", "源石碎石上限", "number"],
        ["fight.priority", "非活动期补库存优先级（chips / purchase_certificates / materials / lmd / skill_summaries）", "list"],
        ["fight.material_stages", "非活动期材料对应主线关", "map"],
        ["fight.fallback_stages", "兜底刷图关卡", "list"],
        ["core.Fight.series", "连战次数（0 为自动）", "number"],
        ["core.Fight.medicine_expire_days", "临期理智药天数", "number"],
      ],
    ],
    [
      "活动与商店",
      [
        ["sidestory.shop_blacklist", "活动商店黑名单", "list"],
      ],
    ],
    [
      "基建与加工",
      [
        ["infrast.file", "固定基建排班文件", "text"],
        ["infrast.plans", "多方案映射（gold/exp/orundum/…）", "map"],
        ["infrast.plan_index", "排班序号（auto 或数字）", "index"],
        ["infrast.facility_order", "基建设施执行顺序", "list"],
        [
          ["infrast.inventory.rock_exit", "infrast.inventory.rock_enter"],
          "固源岩退出 / 进入阈值",
          "number",
        ],
        [
          ["infrast.inventory.device_exit", "infrast.inventory.device_enter"],
          "装置退出 / 进入阈值",
          "number",
        ],
        ["infrast.inventory.lmd_min", "龙门币最低保留", "number"],
        [
          ["infrast.inventory.gold_low", "infrast.inventory.gold_high"],
          "赤金低 / 高水位",
          "number",
        ],
        [
          ["infrast.inventory.shards_low", "infrast.inventory.shards_high"],
          "源石碎片低 / 高水位",
          "number",
        ],
        ["infrast.processing.strategy", "专职加工干员策略（按顺序，水位取自库存保持）", "map"],
        ["core.Infrast.replenish", "贸易站补货", "bool"],
        ["core.Infrast.continue_training", "继续专精训练", "bool"],
        ["core.Infrast.dorm_notstationed_enabled", "宿舍未进驻干员", "bool"],
        ["core.Infrast.dorm_trust_enabled", "宿舍信赖干员", "bool"],
      ],
    ],
    [
      "九色鹿因果加工",
      [
        [
          "infrast.processing.nine_colored_deer.padding_materials",
          "垫刀原料顺序（按库存保持保留；卷1/卷2 自动额外保留 20/50）",
          "list",
        ],
      ],
    ],
    [
      "公招、信用与奖励",
      [
        ["credit.support_battle", "助战信用战（每日一次）", "bool"],
        ["core.Mall.force_shopping_if_credit_full", "信用溢出强制购买", "bool"],
        ["core.Mall.buy_first", "信用商店优先购买", "list"],
        ["core.Mall.blacklist", "信用商店黑名单", "list"],
        ["core.Recruit.times", "公招次数", "number"],
        ["core.Recruit.refresh", "刷新低星词条", "bool"],
        ["core.Recruit.select", "选中星级", "list"],
        ["core.Recruit.confirm", "确认招募星级", "list"],
        ["core.Recruit.preserve_tags", "保留词条", "list"],
        ["core.Recruit.level3_recruitment_permit_reserve", "三星招募许可保留数", "number"],
        ["core.Award.mail", "领取邮件", "bool"],
        ["core.Award.recruit", "领取免费公招", "bool"],
        ["core.Award.orundum", "领取合成玉活动", "bool"],
        ["core.Award.mining", "领取开采许可", "bool"],
        ["core.Award.specialaccess", "领取月卡/特惠", "bool"],
        ["core.Award.signinevent", "领取签到活动", "bool"],
      ],
    ],
    [
      "专项与核心参数",
      [
        ["sss.file", "保全派驻作业文件", "text"],
        ["sss.tool_men", "保全工具人编队（留空直跑原生）", "map"],
        ["core.StartUp.start_game_enabled", "自动启动游戏客户端", "bool"],
        ["core.Copilot.ignore_requirements", "抄作业忽略练度要求", "bool"],
        ["core.StrongholdProtocol.mode", "卫戍模式（score / badge）", "text"],
        ["core.StrongholdProtocol.runs", "卫戍执行次数", "number"],
        ["core.StrongholdProtocol.attempts", "卫戍章尝试次数", "number"],
      ],
    ],
  ];

  function deepClone(value) {
    return value === undefined ? undefined : JSON.parse(JSON.stringify(value));
  }

  function getPath(obj, path) {
    if (!obj || typeof obj !== 'object') return undefined;
    let cur = obj;
    for (const key of path.split('.')) {
      if (cur == null || typeof cur !== 'object' || !(key in cur)) return undefined;
      cur = cur[key];
    }
    return cur;
  }

  function setPath(obj, path, value) {
    const keys = path.split('.');
    let cur = obj;
    for (let i = 0; i < keys.length - 1; i++) {
      const key = keys[i];
      if (!cur[key] || typeof cur[key] !== 'object' || Array.isArray(cur[key])) {
        cur[key] = {};
      }
      cur = cur[key];
    }
    cur[keys[keys.length - 1]] = value;
  }

  function deletePath(obj, path) {
    const keys = path.split('.');
    const trail = [];
    let cur = obj;
    for (let i = 0; i < keys.length - 1; i++) {
      if (!cur || typeof cur !== 'object') return;
      trail.push([cur, keys[i]]);
      cur = cur[keys[i]];
    }
    if (cur && typeof cur === 'object') {
      delete cur[keys[keys.length - 1]];
    }
    for (let i = trail.length - 1; i >= 0; i--) {
      const [parent, key] = trail[i];
      if (
        parent[key] &&
        typeof parent[key] === 'object' &&
        !Array.isArray(parent[key]) &&
        Object.keys(parent[key]).length === 0
      ) {
        delete parent[key];
      }
    }
  }

  function fmtTime(input) {
    if (input == null || input === '') return '—';
    const d = typeof input === 'number' ? new Date(input * 1000) : new Date(input);
    if (Number.isNaN(d.getTime())) return String(input);
    const pad = (n) => String(n).padStart(2, '0');
    return `${pad(d.getMonth() + 1)}-${pad(d.getDate())} ${pad(d.getHours())}:${pad(d.getMinutes())}:${pad(d.getSeconds())}`;
  }

  function fmtShortTime(epochSec) {
    if (!epochSec) return '—';
    const d = new Date(epochSec * 1000);
    if (Number.isNaN(d.getTime())) return '—';
    const pad = (n) => String(n).padStart(2, '0');
    const now = new Date();
    const sameDay =
      d.getFullYear() === now.getFullYear() &&
      d.getMonth() === now.getMonth() &&
      d.getDate() === now.getDate();
    return sameDay
      ? `${pad(d.getHours())}:${pad(d.getMinutes())}`
      : `${pad(d.getMonth() + 1)}-${pad(d.getDate())} ${pad(d.getHours())}:${pad(d.getMinutes())}`;
  }

  function fmtRelative(epochSec) {
    if (!epochSec) return '';
    const diff = epochSec - Math.floor(Date.now() / 1000);
    const abs = Math.abs(diff);
    const m = Math.floor(abs / 60);
    const h = Math.floor(m / 60);
    const label = h > 0 ? `${h}h${m % 60}m` : m > 0 ? `${m}m` : `${abs}s`;
    return diff >= 0 ? `${label} 后` : `${label} 前`;
  }

  function fmtDuration(startSec) {
    if (!startSec) return '0s';
    const sec = Math.max(0, Math.floor(Date.now() / 1000) - startSec);
    const m = Math.floor(sec / 60);
    const s = sec % 60;
    return m > 0 ? `${m}m ${String(s).padStart(2, '0')}s` : `${s}s`;
  }

  function taskLabel(id) {
    return TASK_MAP[id] ? TASK_MAP[id].label : id;
  }

  function taskShort(id) {
    return TASK_MAP[id] ? TASK_MAP[id].short : id;
  }

  function phaseMeta(phase) {
    const key = String(phase || '').toLowerCase();
    return PHASE_LABELS[key] || { text: phase || '未知', tone: '' };
  }

  window.PlannerSchema = {
    ROUTINE_TASKS,
    SPECIAL_TASKS,
    ALL_TASKS,
    TASK_MAP,
    WEEKDAYS,
    policySections,
    deepClone,
    getPath,
    setPath,
    deletePath,
    fmtTime,
    fmtShortTime,
    fmtRelative,
    fmtDuration,
    taskLabel,
    taskShort,
    phaseMeta,
  };
})();
