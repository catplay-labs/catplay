/* LynxAir system-owned console. No network dependencies. */
(function (root) {
  'use strict';
  const requests = new Set(), waits = new Map();
  let pageSuspended = false;
  const paused = () => pageSuspended || Boolean(root.document?.hidden);
  const pauseError = () => new Error('页面已暂停，操作可能已受理；返回页面后请核对当前状态。');
  const delay = ms => new Promise((resolve,reject) => {
    if (paused()) { reject(pauseError()); return; }
    const timer = setTimeout(() => { waits.delete(timer); resolve(); },ms);
    waits.set(timer,reject);
  });
  function validName(name) { return /^[\x20-\x7e]{1,32}$/.test(name) && name.trim().length > 0; }
  function errorText(error) { return error instanceof Error ? error.message : String(error); }
  function report(context, error) { console.error(context, error, error && error.stack); }
  async function request(path, body, {fetcher = root.fetch.bind(root), timeout = 6000, type = 'json'} = {}) {
    if (paused()) throw pauseError();
    const controller = new AbortController();
    requests.add(controller);
    const timer = setTimeout(() => controller.abort(), timeout);
    try {
      const options = {cache: 'no-store', signal: controller.signal, headers: {}};
      if (body !== undefined) {
        options.method = 'POST';
        options.headers = {'Content-Type': 'application/json', 'X-P2L-Control': '1'};
        options.body = JSON.stringify(body);
      }
      const response = await fetcher(path, options);
      if (!response.ok) {
        const error = new Error(`HTTP ${response.status}：${(await response.text()).slice(0, 600)}`);
        error.status = response.status;
        throw error;
      }
      const data = type === 'blob' ? await response.blob() : type === 'text' ? await response.text() : await response.json();
      return {status: response.status, data};
    } catch (error) {
      if (controller.signal.aborted) throw paused() ? pauseError() : new Error(`请求超时：${path}`, {cause: error});
      throw error;
    } finally { clearTimeout(timer); requests.delete(controller); }
  }
  function appLabel(app) {
    if (!app) return ['状态不可用', 'warn'];
    return ({running: ['正在运行', 'good'], stopped: ['已停止', 'warn'], stopping: ['正在停止', 'warn'], waiting: ['等待重新启动', 'warn'], waiting_network: ['等待系统网络就绪', 'warn'], unresponsive: ['无响应', 'bad'], crashed: ['异常退出', 'bad'], failed: ['启动失败', 'bad']})[app.state] || [`状态：${app.state ?? '未提供'}`, 'warn'];
  }
  function completed(action, before, after) {
    if (action === 'reboot' || action === 'factory-reset') return Boolean(before?.system?.boot_id && after?.system?.boot_id && before.system.boot_id !== after.system.boot_id);
    const app = after?.app;
    if (!app) return false;
    if (action === 'stop') return app.state === 'stopped';
    if (action === 'start') return app.state === 'running';
    if (action === 'restart') return app.state === 'running' && ((before?.app?.generation != null && app.generation != null && app.generation > before.app.generation) || (before?.app?.pid != null && app.pid != null && app.pid !== before.app.pid));
    return false;
  }
  async function waitForAction(action, before, {read, onUpdate = () => {}, sleep = delay, attempts = 30} = {}) {
    for (let i = 0; i < attempts; i++) {
      await sleep(1500);
      if (paused()) throw pauseError();
      try {
        const current = await read();
        onUpdate(current);
        if (completed(action, before, current)) return current;
      } catch (error) { report(`等待${action}完成，状态暂不可读`, error); }
    }
    throw new Error('请求已受理，但尚未确认完成。请检查当前状态；设备重启后可能需要重新连接热点。');
  }
  function updateDisabled(buttons, {available, busy = false, hardware = true, config = true}) {
    for (const button of buttons) {
      button.disabled = !available || busy || (button.hasAttribute('data-hardware') && !hardware) || (button.id === 'save-config' && !config);
      button.setAttribute('aria-busy', String(busy));
    }
  }
  async function confirmedAction(message, operation, confirm = root.confirm.bind(root)) {
    if (message && !confirm(message)) return false;
    await operation();
    return true;
  }
  function visiblePolling(operation, interval, {document = root.document, events = root, timers = root} = {}) {
    let timer = null, running = false, suspended = false, disposed = false;
    const active = () => !disposed && !suspended && !document.hidden;
    const pause = () => { if (timer !== null) timers.clearTimeout(timer); timer = null; };
    async function run() {
      if (!active() || running) return;
      pause(); running = true;
      try { await operation(); }
      catch (error) { report('页面状态刷新失败', error); }
      finally {
        running = false;
        if (active()) timer = timers.setTimeout(run, interval);
      }
    }
    const visibility = () => { if (document.hidden) pause(); else run(); };
    const hide = () => { suspended = true; pause(); };
    const show = () => { suspended = false; run(); };
    document.addEventListener('visibilitychange', visibility);
    events.addEventListener('pagehide', hide);
    events.addEventListener('pageshow', show);
    run();
    return () => {
      disposed = true; pause();
      document.removeEventListener('visibilitychange', visibility);
      events.removeEventListener('pagehide', hide);
      events.removeEventListener('pageshow', show);
    };
  }
  const exported = {request, validName, appLabel, completed, waitForAction, updateDisabled, confirmedAction, visiblePolling};
  if (typeof module !== 'undefined' && module.exports) module.exports = exported;
  if (!root.document) return;
  const doc = root.document, byId = id => doc.getElementById(id), page = doc.body.dataset.page;
  let system = null, systemOnline = false, systemBusy = false, appOnline = false, appBusy = false, huReady = false, config = null, collection = null, diagOnline = false, diagBusy = false, lastLive = null;
  const absent = '未提供';
  const callLabel = {
    auto:'自动（跟随车机）', duplex_ch5:'CH5 VR 全双工', duplex_ch3_ch5:'CH3 MEDIA + CH5 MIC',
    duplex_ch4_ch5:'CH4 TTS + CH5 MIC', downlink_only:'CH4 TTS 仅下行', muted:'静音'
  };
  const siriLabel = {auto:'自动（跟随车型）',ch5:'CH5 VR 半双工',ch4:'CH5 → CH4 TTS 半双工',ch5_duplex:'CH5 VR 全双工'};
  const hangupModeLabel = {off:'关闭',borrow:'Borrow（借还）',take:'Take（抢占后释放）'};
  const show = (id, value) => { const node = byId(id); if (node) node.textContent = value == null ? absent : String(value); };
  const json = value => value == null ? '尚无数据' : JSON.stringify(value, null, 2);
  const bool = value => value == null ? absent : value ? '是' : '否';
  const now = () => new Date().toLocaleTimeString('zh-CN', {hour12: false});
  const clock = value => value == null ? absent : new Date(value).toLocaleString('zh-CN', {hour12: false});
  function notice(message, tone = 'good') { show('notice', message); byId('notice').hidden = false; byId('notice').dataset.tone = tone; }
  function failure(context, error) { report(context, error); notice(`${context}：${errorText(error)}`, 'bad'); }
  function badge(id, text, tone) { show(id, text); if (byId(id)) byId(id).dataset.tone = tone; }
  function gates() {
    updateDisabled(doc.querySelectorAll('[data-system]'), {available: systemOnline, busy: systemBusy});
    for (const button of doc.querySelectorAll('[data-system-action]')) {
      if (button.dataset.systemAction === 'start' && ['running','stopping'].includes(system?.app?.state)) button.disabled = true;
      if (button.dataset.systemAction === 'stop' && system?.app?.state === 'stopped') button.disabled = true;
    }
    updateDisabled(doc.querySelectorAll('[data-app]'), {available: appOnline, busy: appBusy || systemBusy, hardware: huReady, config: config !== null});
    if (byId('config-fields')) byId('config-fields').disabled = !appOnline || appBusy || systemBusy || !config;
    if (!appOnline) {
      show('siri-applied', '无法确认');
      show('call-active', '无法确认');
    }
    for (const button of doc.querySelectorAll('[data-collection]')) button.disabled = !diagOnline || diagBusy || (button.dataset.collection === 'stop' ? !collection?.active : Boolean(collection?.active));
    if (byId('mark')) byId('mark').disabled = !diagOnline || diagBusy;
  }
  function renderIdentity(device) {
    for (const [id, key] of [['current-name','current_name'],['device-id','device_id'],['serial','serial'],['hostname','hostname'],['factory-mac','factory_mac']]) show(id, device?.[key]);
    show('name-pending', device?.name_requires_reboot ? `待生效名称：${device.pending_name} · 下次启动设备时应用` : '没有待生效的名称');
    const input = byId('device-name');
    if (input && !input.dataset.edited && device) input.value = device.pending_name ?? device.current_name ?? '';
  }
  function renderSystem(value) {
    system = value;
    systemOnline = true;
    if (page === 'system') {
      const [label, tone] = appLabel(value.app);
      badge('app-badge', label, tone); show('app-state', label);
      show('app-reason', value.app_error || (value.app ? `PID：${value.app.pid ?? absent} · 上次退出码：${value.app.last_exit == null ? absent : value.app.last_exit === -1 ? '尚无退出记录' : json(value.app.last_exit)}` : '主程序状态不可用，不能据此判定已经崩溃。'));
      renderIdentity(value.device);
      show('system-updated', `最后更新：${now()}`);
      show('system-uptime', value.system?.uptime_seconds == null ? absent : `${Math.floor(value.system.uptime_seconds / 3600)} 小时 ${Math.floor(value.system.uptime_seconds / 60) % 60} 分钟`);
      for (const [id,key] of [['firmware','firmware'],['kernel','kernel'],['boot-id','boot_id']]) show(id, value.system?.[key]);
      show('system-raw', json({system: value.system, services: value.services, app: value.app, app_error: value.app_error, snapshot_error: value.snapshot_error}));
    }
    if (page === 'carlife' && !appOnline && !lastLive && value.carlife_snapshot?.status) {
      try { renderCarLife(value.carlife_snapshot.status, false, value.carlife_snapshot); }
      catch (error) { report('读取系统保存的 CarLife 快照失败', error); show('carlife-updated', `快照不可用：${errorText(error)}`); }
    }
    gates();
  }
  async function pollSystem() {
    try { renderSystem((await request('/system/api/status')).data); }
    catch (error) {
      report('读取系统状态失败', error); systemOnline = false;
      if (page === 'system') { badge('app-badge', '状态不可用', 'warn'); show('app-state', '无法读取当前状态'); show('app-reason', `系统服务暂不可达：${errorText(error)}。先前数据仅供参考。`); }
      gates();
    }
  }
  const confirmations = {
    stop: '停止主程序？手机与车机连接会中断，系统页面和日志诊断仍可使用。',
    restart: '重启主程序？手机与车机连接会暂时中断。',
    reboot: '软件重启设备？连接会暂时中断，请在重新连接热点后确认结果。',
    'reset-app': '恢复 CarLife 默认参数？建议先下载诊断包。主程序会安全停止；保留系统名称、网络、配对和日志。',
    'factory-reset': '恢复出厂设置并软件重启？请先下载诊断包。将恢复默认热点密码，清除用户配置、配对、重连记录和日志；保留固定 ID、MAC、当前固件、校准与认证材料。'
  };
  async function systemAction(action) {
    if (systemBusy || !systemOnline) return;
    await confirmedAction(confirmations[action], async () => {
      systemBusy = true; gates();
      const before = system;
      try {
        notice('正在提交操作，请保持页面打开…', 'warn');
        const path = ['start','stop','restart'].includes(action) ? `/system/api/app/${action}` : `/system/api/${action}`;
        const result = await request(path, ['start','stop','restart'].includes(action) ? {} : {confirm: true}, {timeout: action === 'reset-app' ? 16000 : 12000});
        if (action === 'reset-app') {
          notice(result.status === 202 ? '恢复请求已受理，尚未确认参数恢复完成。请查看系统状态并重新读取 CarLife 配置。' : '系统已返回参数恢复结果。请重新读取 CarLife 配置；需要运行时可在此启动主程序。', result.status === 202 ? 'warn' : 'good');
          await pollSystem();
        } else {
          notice('请求已受理，正在核对实际状态变化…', 'warn');
          await waitForAction(action, before, {read: async () => (await request('/system/api/status')).data, onUpdate: renderSystem});
          notice(action === 'factory-reset' ? '已确认设备重新启动。请检查当前名称与配对状态，确认恢复结果。' : '已确认操作后的实际状态。');
        }
      } catch (error) { failure('操作未确认完成', error); }
      finally { systemBusy = false; gates(); }
    });
  }
  for (const button of doc.querySelectorAll('[data-system-action]')) button.addEventListener('click', () => systemAction(button.dataset.systemAction));
  if (byId('wifi-form')) {
    const input = byId('wifi-password'), confirm = byId('wifi-confirm');
    for (const field of [input, confirm]) field.addEventListener('input', () => {
      input.setCustomValidity(''); confirm.setCustomValidity('');
    });
    byId('wifi-form').addEventListener('submit', async event => {
      event.preventDefault();
      if (systemBusy || !systemOnline) return;
      const password = input.value;
      if (!/^[\x20-\x7e]{8,63}$/.test(password) || !password.trim()) {
        input.setCustomValidity('请输入 8–63 个可打印 ASCII 字符，不能全为空格。');
        input.reportValidity();
        return;
      }
      if (password !== confirm.value) {
        confirm.setCustomValidity('两次输入的密码不一致。');
        confirm.reportValidity();
        return;
      }
      systemBusy = true; gates(); notice('正在保存热点密码…', 'warn');
      try {
        await request('/system/api/wifi-password', {password});
        input.value = confirm.value = '';
        notice('热点密码已保存。下次启动设备后，请用新密码重新连接 Wi-Fi。');
      } catch (error) { failure('保存热点密码失败', error); }
      finally { systemBusy = false; gates(); }
    });
  }
  if (byId('name-form')) {
    byId('device-name').addEventListener('input', () => { byId('device-name').dataset.edited = '1'; byId('device-name').setCustomValidity(''); });
    byId('name-form').addEventListener('submit', async event => {
      event.preventDefault(); if (systemBusy || !systemOnline) return;
      const name = byId('device-name').value;
      if (!validName(name)) { byId('device-name').setCustomValidity('请输入 1–32 个可打印 ASCII 字符，不能全为空格。'); byId('device-name').reportValidity(); return; }
      systemBusy = true; gates(); notice('正在保存设备名称…', 'warn');
      try { const result = await request('/system/api/name', {name}); renderIdentity(result.data); notice('名称已保存，下次启动设备时生效。当前 Wi-Fi 和蓝牙名称保持到本次运行结束。'); }
      catch (error) { failure('保存名称失败', error); }
      finally { systemBusy = false; gates(); }
    });
  }
  function renderCarLife(value, live, snapshot) {
    const sections = value.sections;
    if (!sections || typeof sections !== 'object') throw new Error('CarLife 状态缺少 sections');
    huReady = live && sections.carlife?.attached === true;
    const stage = sections.connection_ui?.state;
    show('phone-state', ({waiting:'等待手机连接',connecting:'手机连接中',pairing:'等待配对确认',phone:'手机投屏通道已打开'})[stage] || `阶段：${stage ?? absent}`);
    show('hu-state', sections.carlife?.state ?? (sections.carlife?.attached === false ? '未连接车机' : absent));
    const transport = sections.carlife_transport;
    show('transport-state', transport?.mode === 'usb' ? `USB AOA · 发送 ${transport.tx_frames ?? absent} 帧 / 接收 ${transport.rx_frames ?? absent} 帧` : transport?.mode === 'tcp' ? `TCP 联调 · 发送 ${transport.sent ?? absent} / 接收 ${transport.received ?? absent}` : '传输状态未提供');
    for (const [id,value] of [['video-frames',sections.carlife?.video_frames],['video-fps',sections.carlife?.video_queued_fps],['video-rejected',sections.video_queue?.rejected],['video-idr',bool(sections.video_queue?.awaiting_idr)],['mic-requested',bool(sections.microphone?.requested)],['mic-written',bool(sections.microphone?.start_written)],['mic-queue',sections.microphone?.queued_samples],['mic-silence',sections.microphone?.silence_samples]]) show(id,value);
    const audio = byId('audio-metrics'); audio.replaceChildren();
    for (const [key,label] of [['Media','音乐'],['Nav','导航'],['Speech','Siri'],['Telephony','通话'],['Alert','提示音']]) {
      const item = doc.createElement('div'); item.className = 'metric';
      const title = doc.createElement('span'); title.textContent = `${label} · 提交 / 丢弃样本`;
      const number = doc.createElement('strong'), counts = sections[`audio_${key}`]; number.textContent = counts ? `${counts.samples ?? absent} / ${counts.dropped_samples ?? absent}` : absent;
      item.append(title, number); audio.append(item);
    }
    show('debug-mode', value.debug_mode == null ? absent : value.debug_mode ? '开启' : '关闭');
    for (const [id,data] of [['keys',sections.hid],['touch',value.touch],['rings',value.rings],['carlife-raw',value]]) show(id,json(data));
    show('app-logs', value.log_tail ?? '没有可用日志'); show('protocol', value.protocol_tail ?? '详细协议缓存未开启或没有记录');
    const recovery = sections.main_audio_recovery;
    if (recovery) {
      const sourceLabel = recovery.source === 'hangup' ? '自动 (hangup)' : recovery.source === 'manual' ? '手动 (manual)' : (recovery.source ?? absent);
      const resultLabel = ({ok:'成功 (ok)',skipped:'跳过 (skipped)',error:'失败 (error)'})[recovery.result] || (recovery.result ?? absent);
      const delayText = recovery.delay_ms == null ? '—' : `${recovery.delay_ms} ms`;
      const atText = recovery.at_ms == null ? absent : `启动后 ${(recovery.at_ms / 1000).toFixed(1)} 秒`;
      const ageText = recovery.at_ms != null && value.uptime_ms != null ? `${Math.max(0, Math.floor((value.uptime_ms - recovery.at_ms) / 1000))} 秒前` : absent;
      show('main-audio-recovery', `${resultLabel} · ${sourceLabel} · ${recovery.mode ?? absent} · 延迟 ${delayText}`);
      const details = [`返回 main_audio：${recovery.main_audio ?? '—'}`, `${atText}（${ageText}）`];
      if (recovery.error) details.push(`原因：${recovery.error}`);
      show('main-audio-recovery-detail', details.join(' · '));
    } else {
      show('main-audio-recovery', '尚无记录');
      show('main-audio-recovery-detail', '尚未执行');
    }
    if (live) {
      const call = sections.call;
      show('call-active', call ? `${callLabel[call.mode]}（${call.overridden ? '手动' : '自动'}）` : '未在通话');
      show('siri-applied', siriLabel[sections.configuration?.applied_siri_reply_channel]);
      lastLive = now(); show('carlife-updated', `最后更新：${lastLive} · 本页成功读取时间`);
    }
    else show('carlife-updated', `陈旧快照 · 快照所属启动后 ${snapshot.updated_monotonic_ms == null ? '未知' : (snapshot.updated_monotonic_ms / 1000).toFixed(1)} 秒保存 · 不是实时状态`);
  }
  async function pollCarLife() {
    try {
      const {data} = await request('/carlife/api/status');
      renderCarLife(data, true); appOnline = true;
      badge('carlife-badge', '数据可读取', 'good'); show('carlife-connection', '主程序已响应 · 不代表车机已经播放');
      byId('app-disabled-reason').hidden = true;
      if (!config) await loadConfig();
    } catch (error) {
      report('读取 CarLife 状态失败', error); appOnline = false; huReady = false;
      badge('carlife-badge', '当前数据不可用', 'warn'); show('carlife-connection', `主程序数据不可用：${errorText(error)}`);
      show('app-disabled-reason', '依赖主程序的配置和硬件测试已停用。可前往系统管理启动或重启主程序；日志诊断仍由系统提供。'); byId('app-disabled-reason').hidden = false;
      if (lastLive) show('carlife-updated', `最后成功读取：${lastLive} · 以下为陈旧数据`);
      else if (system?.carlife_snapshot?.status) {
        try { renderCarLife(system.carlife_snapshot.status, false, system.carlife_snapshot); }
        catch (snapshotError) { report('读取离线 CarLife 快照失败', snapshotError); show('carlife-updated', `快照不可用：${errorText(snapshotError)}`); }
      }
    }
    gates();
  }
  const roles = [['media','媒体'],['telephony','通话'],['speech_recognition','语音识别'],['alert','提示音'],['nav','导航']];
  if (byId('latencies')) for (const [role,label] of roles) {
    const title = doc.createElement('span'); title.textContent = label; byId('latencies').append(title);
    for (const direction of ['input','output']) { const input = doc.createElement('input'); Object.assign(input,{type:'number',min:'0',max:'2000',required:true}); input.dataset.path = `audio_latencies_ms.${role}.${direction}`; input.setAttribute('aria-label', `${label}${direction === 'input' ? '输入' : '输出'}延迟毫秒`); byId('latencies').append(input); }
  }
  function showSavedConfig(value) {
    show('call-saved', callLabel[value.telephony_mode]);
    show('siri-saved', siriLabel[value.siri_reply_channel]);
    if (value.hangup_recovery) show('hangup-saved', `${hangupModeLabel[value.hangup_recovery.mode] ?? value.hangup_recovery.mode} · ${value.hangup_recovery.delay_ms} ms`);
    show('persist-dir', value.persist_dir);
    config = value;
  }
  const fields = Object.fromEntries(Array.from(doc.querySelectorAll('[data-path]'), input => [input.dataset.path, input]));
  const siriHelp = {
    auto:'默认跟随车型。目前通用和本田配置均使用 CH4 TTS 半双工。',
    ch5:'先用 CH5 MIC 收音，再用 CH5 VR 回复。',
    ch4:'先用 CH5 MIC 收音，收音结束后切到 CH4 TTS 回复。',
    ch5_duplex:'CH5 VR 回复时可同时用 CH5 MIC 收音，需手机请求录音且车机支持。'
  };
  const callHelp = {
    auto:'按车机配置选择。当前通用和本田 20772104 配置都使用 CH4 TTS 仅下行。',
    duplex_ch5:'CH5 VR 下行播放，CH5 MIC 收音上行。需车机支持全双工。',
    duplex_ch3_ch5:'CH3 MEDIA 下行播放，CH5 MIC 收音上行。',
    duplex_ch4_ch5:'CH4 TTS 下行播放，CH5 MIC 收音上行。',
    downlink_only:'仅用 CH4 TTS 播放通话声音，不使用车机麦克风。',
    muted:'不通过 CarLife 播放通话声音或收音。'
  };
  const hangupHelp = {
    off:'挂断后不自动执行主音频恢复，适用于非原车 HFP 或无需兼容处理的车型。保存后立即热生效。',
    borrow:'挂断后等待设定延迟，若无通话且 Siri 空闲，执行 BorrowMainAudio → UnborrowMainAudio。保存后立即热生效。',
    take:'挂断后等待设定延迟，若无通话且 Siri 空闲，执行 TakeMainAudio → UntakeMainAudio。保存后立即热生效。'
  };
  function updateAudioFields() {
    show('siri-help', siriHelp[fields.siri_reply_channel.value]);
    show('telephony-help', callHelp[fields.telephony_mode.value]);
    if (fields['hangup_recovery.mode']) show('hangup-help', hangupHelp[fields['hangup_recovery.mode'].value]);
    const media = fields.telephony_mode.value === 'duplex_ch3_ch5';
    const voice = fields['playback.voice_buffer_ms'].value;
    fields['playback.nav_start_ms'].max = voice;
    fields['playback.speech_start_ms'].max = voice;
    fields['playback.telephony_start_ms'].max = media ? fields['playback.media_start_ms'].max : voice;
  }
  if (byId('config-form')) byId('config-form').addEventListener('input',updateAudioFields);
  async function loadConfig() {
    try {
      const value = (await request('/carlife/api/config')).data;
      for (const input of doc.querySelectorAll('[data-path]')) {
        const field = input.dataset.path.split('.').reduce((value,key) => value?.[key], value);
        if (field == null) throw new Error(`配置缺少字段：${input.dataset.path}`);
        input.value = field;
      }
      updateAudioFields();
      showSavedConfig(value);
      show('config-state', '已读取配置。');
    } catch (error) { config = null; report('读取 CarLife 配置失败', error); show('config-state',`配置不可用：${errorText(error)}`); }
    gates();
  }
  if (byId('config-form')) byId('config-form').addEventListener('submit',async event => {
    event.preventDefault(); if (!appOnline || appBusy || !config) return;
    const replacement = JSON.parse(JSON.stringify(config));
    for (const input of doc.querySelectorAll('[data-path]')) { const path = input.dataset.path.split('.'), key = path.pop(), parent = path.reduce((value,key) => value[key],replacement); parent[key] = input.type === 'number' || input.dataset.number ? Number(input.value) : input.value; }
    appBusy = true; gates(); notice('正在保存 CarLife 配置…','warn');
    try {
      const result = await request('/carlife/api/config',replacement);
      if (result.status === 202) { notice('保存请求已受理，尚未确认完成。','warn'); return; }
      const modeChanged = config.telephony_mode !== result.data.config.telephony_mode;
      const hangupChanged = config.hangup_recovery?.mode !== result.data.config.hangup_recovery?.mode
        || config.hangup_recovery?.delay_ms !== result.data.config.hangup_recovery?.delay_ms;
      showSavedConfig(result.data.config);
      const parts = ['配置已保存。'];
      if (modeChanged) parts.push('通话模式从下次通话生效。');
      if (hangupChanged) parts.push('挂断后主音频恢复已立即热生效。');
      if (result.data.requires_restart) parts.push('请到系统管理页重启主程序，使其他参数生效。');
      notice(parts.join(''));
    }
    catch (error) { failure('保存配置失败',error); }
    finally { appBusy = false; gates(); }
  });
  async function download(path, filename, timeout = 30000, body) {
    const result = await request(path,body,{type:'blob',timeout});
    if (result.status === 202) throw new Error('导出请求已受理，文件尚未生成，请稍后重试。');
    const url = URL.createObjectURL(result.data), link = doc.createElement('a'); link.href = url; link.download = filename; doc.body.append(link); link.click(); link.remove(); setTimeout(() => URL.revokeObjectURL(url), 60000);
  }
  if (byId('hu-sample')) byId('hu-sample').addEventListener('click', async () => {
    if (!appOnline || appBusy) return;
    appBusy = true; gates();
    try {
      await download('/carlife/api/diag/hu-sample.json','hu-sample.json',15000,{});
      show('hu-sample-result','已请求下载，请在断电前确认文件已保存。');
    } catch (error) {
      failure('下载车机样本失败',error);
      show('hu-sample-result', '下载失败：'+errorText(error));
    } finally { appBusy = false; gates(); }
  });
  const probePath = '/carlife/api/diag/ch4_ch5_duplex';
  function probeSummary(mode, data) {
    const count = n => Number.isSafeInteger(n) && n >= 0;
    if (data.mode !== mode || ![data.tone_hz,data.tone_ms,data.queued_packets,data.written_packets].every(count)
        || !Array.isArray(data.phases) || data.phases.length !== 1) {
      throw new Error('测试结果缺少有效的测试音或阶段数据');
    }
    const [sample] = data.phases;
    if (sample?.phase !== mode || ![sample.observation_ms,sample.ch5_packets,sample.ch5_bytes].every(count)) {
      throw new Error('CH5 统计无效');
    }
    const last = sample.last_pcm_ms;
    if (last !== null && !count(last)) throw new Error('CH5 末包时间无效');
    const rms = sample.ch5_rms_s16;
    if (rms !== null && !(Number.isFinite(rms) && rms >= 0)) throw new Error('CH5 RMS 无效');
    const signal = !sample.ch5_packets ? '无包' : rms === null ? '无有效样本' : rms === 0 ? '样本全零' : '有非零样本';
    const timing = last === null ? '—' : '距本阶段开始 ' + last + ' ms';
    const level = rms === null ? '—' : Number(rms.toPrecision(5));
    return [`CH3 测试音 ${data.tone_hz} Hz · ${data.tone_ms} ms`,
      `已入队 ${data.queued_packets} 包，已写出 ${data.written_packets} 包。是否能听到请以车内试听为准。`,
      '', `CH3 媒体与 CH5 收音 · 观察 ${sample.observation_ms} ms`,
      `CH5 ${sample.ch5_packets} 包 / ${sample.ch5_bytes} 字节`,
      `RMS ${level}（${signal}）`, `最后一包 PCM · ${timing}`].join('\n');
  }
  const stopProbe = byId('cancel-probe');
  let probeId, stopRequest;
  async function requestStop(id) {
    stopProbe.disabled = true;
    show('hardware-result','正在请求停止测试…');
    try {
      const {status,data} = await request(probePath,{mode:'cancel',probe_id:id});
      if (status !== 200 || data?.stop_requested !== true) throw new Error('主程序未确认停止请求');
      if (!stopProbe.hidden) show('hardware-result','已请求停止，正在等待测试结束…');
      return true;
    } catch (error) {
      report('请求停止测试失败',error);
      if (!stopProbe.hidden) {
        show('hardware-result',`停止请求失败，仍在等待测试结果。可重试停止。\n${errorText(error)}`);
        stopProbe.disabled = false;
      }
      return false;
    }
  }
  if (stopProbe) stopProbe.addEventListener('click', () => {
    if (stopProbe.hidden || stopProbe.disabled) return;
    stopRequest = requestStop(probeId);
    return stopRequest;
  });
  for (const button of doc.querySelectorAll('[data-hardware]')) button.addEventListener('click', async () => {
    if (!appOnline || !huReady || appBusy) return;
    const id = button.id, mode = button.dataset.probe;
    if (id === 'record' && !root.confirm('开始录制 5 秒车机 CH5 麦克风音频并下载 WAV？请告知车内人员。录音不会放进系统诊断包。')) return;
    appBusy = true; gates();
    show('hardware-raw','本次测试暂无原始结果');
    try {
      if (mode) {
        const bytes = root.crypto.getRandomValues(new Uint8Array(16));
        probeId = Array.from(bytes,byte=>byte.toString(16).padStart(2,'0')).join('');
        stopProbe.hidden = false;
        stopProbe.disabled = false;
        show('hardware-result',`${button.textContent}测试中，请持续说话并留意测试音…`);
      } else {
        show('hardware-result', id === 'record' ? '正在录制 5 秒真实 CH5 音频…' : '正在等待车机测试结果…');
      }
      if (id === 'record') {
        await download('/carlife/api/diag/record_ch5.wav','lynxair-ch5-5s.wav',16000);
        show('hardware-result','已收到 WAV 文件，请在浏览器下载中保存。');
        return;
      }
      const defaultSummary = '已收到真实测试结果，请结合原始结果和车机表现判断。';
      const hardwareActions = {
        hud: {path: '/carlife/api/diag/test_hud', body: {}, summary: defaultSummary},
        'recover-main-audio': {path: '/carlife/api/diag/recover_main_audio', body: {mode: 'take'}, summary: '已执行 TakeMainAudio → UntakeMainAudio 恢复 CarPlay 主音频。'},
        'borrow-main-audio': {path: '/carlife/api/diag/recover_main_audio', body: {mode: 'borrow'}, summary: '已执行 BorrowMainAudio → UnborrowMainAudio 借还 CarPlay 主音频。'},
      };
      const action = mode ? undefined : hardwareActions[id] ?? {path: probePath, body: {}, summary: defaultSummary};
      const result = await request(
        mode ? probePath : action.path,
        mode ? {mode,probe_id:probeId} : action.body,
        {timeout:16000},
      );
      show('hardware-raw',json(result.data));
      if (result.status === 202) show('hardware-result','测试请求已受理，尚未收到完成结果。');
      else show('hardware-result',mode ? probeSummary(mode,result.data) : action.summary);
    } catch (error) {
      if (mode && error.status === 409 && await stopRequest) {
        report('停止后音频测试中断',error);
        show('hardware-raw',errorText(error));
        show('hardware-result',`测试已中断。\n${errorText(error)}`);
      } else {
        failure('硬件测试失败',error);
        show('hardware-result',`测试失败：${errorText(error)}`);
      }
    } finally {
      if (mode) {
        stopProbe.hidden = true;
        await stopRequest;
        stopRequest = undefined;
        probeId = undefined;
      }
      appBusy = false; gates();
    }
  });
  function renderCollection(value) {
    if (!value || typeof value.active !== 'boolean') throw new Error('采集状态缺少有效 active 字段');
    collection = value; diagOnline = true;
    badge('collection-badge',value.active ? value.detailed ? '详细采集中' : '普通采集中' : '未在采集', value.active ? 'good' : 'warn');
    show('collection-state',value.active ? '正在临时采集' : '当前没有临时采集');
    for (const [id,data] of [['collection-id',value.id],['collection-start',clock(value.started_ms)],['collection-expiry',clock(value.expires_ms)],['collection-app',value.app_available == null ? absent : value.app_available ? '可用' : '不可用；系统来源仍可采集'],['collection-error',value.last_error ?? '没有报告错误']]) show(id,data);
    show('diagnostics-updated',`最后更新：${now()}`); show('diagnostics-raw',json(value));
    const list = byId('sources'); list.replaceChildren();
    if (!Array.isArray(value.sources) || !value.sources.length) { const item = doc.createElement('li'); item.textContent = '来源清单未提供，无法判断缺失或截断；下载包内清单可进一步核对。'; list.append(item); }
    else for (const source of value.sources) { const item = doc.createElement('li'), title = doc.createElement('strong'), state = doc.createElement('span'), reason = doc.createElement('small'); title.textContent = source.name; state.textContent = `${source.available ? '可用' : '缺失'}${source.truncated ? ' · 已截断' : ''}`; reason.textContent = source.error || (source.available ? '未报告读取错误' : '未提供缺失原因'); if (!source.available || source.truncated) state.className = 'danger-text'; item.append(title,state,reason); list.append(item); }
    gates();
  }
  async function pollCollection() {
    try { renderCollection((await request('/system/api/diagnostics/status')).data); }
    catch (error) { report('读取采集状态失败',error); diagOnline = false; badge('collection-badge','状态不可用','warn'); show('collection-state','无法确认采集状态'); show('collection-error',errorText(error)); gates(); }
  }
  for (const button of doc.querySelectorAll('[data-collection]')) button.addEventListener('click',async () => {
    if (diagBusy || !diagOnline) return;
    diagBusy = true; gates(); notice('正在更新采集状态…','warn');
    const action = button.dataset.collection;
    try {
      const result = await request(`/system/api/diagnostics/${action === 'stop' ? 'stop' : 'start'}`,action === 'stop' ? {} : {detailed: action === 'detailed'});
      if (result.status === 202) {
        notice('采集请求已受理，正在等待读回状态…','warn');
        let matched = false;
        for (let attempt = 0; attempt < 12; attempt++) {
          await delay(1000);
          if (paused()) throw pauseError();
          const current = (await request('/system/api/diagnostics/status')).data;
          renderCollection(current);
          matched = action === 'stop' ? current.active === false : current.active === true && current.detailed === (action === 'detailed');
          if (matched) break;
        }
        if (!matched) throw new Error('采集请求已受理，但尚未确认目标状态。请检查当前采集信息。');
        notice(action === 'stop' ? '已确认采集停止。' : '已确认临时采集开始。');
      }
      else { renderCollection(result.data); notice(action === 'stop' ? '系统已返回停止后的采集状态。' : '系统已返回新的采集状态。'); }
    } catch (error) { failure('更新采集状态失败',error); }
    finally { diagBusy = false; gates(); }
  });
  if (byId('mark-form')) byId('mark-form').addEventListener('submit',async event => {
    event.preventDefault(); if (diagBusy || !diagOnline) return;
    diagBusy = true; gates(); notice('正在记录时间点…','warn');
    try { const result = await request('/system/api/diagnostics/mark',{label:byId('mark-label').value}); notice(result.status === 202 ? '标记请求已受理，尚未确认记录完成。' : '系统已记录时间点，下载的诊断包会保留标记。',result.status === 202 ? 'warn' : 'good'); }
    catch (error) { failure('记录时间点失败',error); }
    finally { diagBusy = false; gates(); }
  });
  if (byId('download-bundle')) byId('download-bundle').addEventListener('click',async () => {
    const button = byId('download-bundle'); button.disabled = true; button.setAttribute('aria-busy','true'); notice('正在生成系统诊断包，请稍候…','warn');
    try {
      try { await request('/carlife/api/status'); }
      catch (error) { report('下载前读取应用诊断失败，继续导出系统来源',error); }
      await download('/system/api/diagnostics/bundle.tar.gz','lynxair-system-diagnostics.tar.gz');
      notice('已收到系统诊断包，请在浏览器下载中保存。');
    }
    catch (error) { failure('下载系统诊断包失败',error); }
    finally { button.disabled = false; button.removeAttribute('aria-busy'); }
  });
  let logsRequest = 0;
  async function pollLogs() {
    const requestId = ++logsRequest;
    try {
      const source = byId('log-source').value;
      let {data} = await request(`/system/api/logs${source ? `?source=${encodeURIComponent(source)}` : ''}`,undefined,{type:'text'});
      if (source === 'app' && requestId === logsRequest) {
        try {
          const status = (await request('/carlife/api/status')).data;
          data += `\n== 主程序内存日志 ==\n${status.log_tail ?? '暂无记录'}`;
        } catch (error) {
          report('读取主程序内存日志失败',error);
          data += `\n主程序内存日志不可用，${errorText(error)}`;
        }
      }
      if (requestId !== logsRequest) return;
      show('raw-logs',data || '该来源未返回日志内容；请检查来源清单。');
      const errors = data.split('\n').filter(line => /\b(error|fatal|panic|failed|failure)\b|错误|异常|失败/i.test(line)).slice(-30);
      show('key-errors',errors.length ? errors.join('\n') : '当前返回范围内未匹配到关键错误；这不代表设备工作正常。'); show('logs-updated',`最后更新：${now()} · 仅当前返回范围`);
    } catch (error) { report('读取系统日志失败',error); if (requestId === logsRequest) show('logs-updated',`日志读取失败：${errorText(error)}。此前内容可能已过期。`); }
  }
  if (byId('log-source')) byId('log-source').addEventListener('change',pollLogs);
  const abortRequests = () => {
    for (const controller of requests) controller.abort();
    for (const [timer,reject] of waits) { clearTimeout(timer); reject(pauseError()); }
    waits.clear();
  };
  doc.addEventListener('visibilitychange', () => { if (doc.hidden) abortRequests(); });
  root.addEventListener('pagehide', () => { pageSuspended = true; abortRequests(); });
  root.addEventListener('pageshow', () => { pageSuspended = false; });
  const repeat = (operation, interval) => visiblePolling(operation, interval);
  if (page === 'system') repeat(pollSystem,3000);
  if (page === 'carlife') { repeat(pollSystem,5000); repeat(pollCarLife,2000); }
  if (page === 'diagnostics') { repeat(pollCollection,3000); repeat(pollLogs,5000); }
  root.addEventListener('offline', () => { systemOnline = false; appOnline = false; diagOnline = false; gates(); notice('浏览器报告网络已断开。此前状态可能已过期，重新连接设备热点后将继续读取。','warn'); });
  root.addEventListener('online', () => notice('网络已连接，正在等待设备接口实际响应…','warn'));
})(typeof globalThis !== 'undefined' ? globalThis : this);
