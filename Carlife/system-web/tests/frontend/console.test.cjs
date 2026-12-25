'use strict';
const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');
const {webcrypto} = require('node:crypto');
const assets = path.resolve(__dirname, '../../assets');
const source = fs.readFileSync(path.join(assets, 'common.js'), 'utf8');
const {request, validName, completed, waitForAction, updateDisabled, confirmedAction, appLabel, visiblePolling} = require(path.join(assets, 'common.js'));
const reply = (data, status = 200) => ({ok: status >= 200 && status < 300, status, json: async () => data, text: async () => String(data)});
class Element {
  constructor(tag = 'div', attributes = {}) {
    this.tagName = tag.toUpperCase(); this.attributes = attributes; this.id = attributes.id || ''; this.dataset = {};
    for (const [key,value] of Object.entries(attributes)) if (key.startsWith('data-')) this.dataset[key.slice(5).replace(/-([a-z])/g,(_,c)=>c.toUpperCase())] = value;
    this.disabled = 'disabled' in attributes; this.hidden = 'hidden' in attributes; this.textContent = ''; this.value = attributes.value || ''; this.type = attributes.type || ''; this.max = attributes.max; this.children = []; this.handlers = {};
  }
  set innerHTML(_) { throw new Error('HTML injection sink used'); }
  hasAttribute(key) { return key in this.attributes; }
  setAttribute(key,value) { this.attributes[key] = value; }
  removeAttribute(key) { delete this.attributes[key]; }
  addEventListener(type,handler) { this.handlers[type] = handler; }
  append(...elements) { this.children.push(...elements); }
  replaceChildren(...elements) { this.children = elements; }
  setCustomValidity(message) { this.validity = message; }
  reportValidity() { return !this.validity; }
  remove() {}
  click() { return this.handlers.click?.({preventDefault() {}}); }
}
function pageHarness(page, fetcher) {
  const html = fs.readFileSync(path.join(assets, `${page}.html`),'utf8'), elements = [];
  for (const match of html.matchAll(/<([a-z][\w-]*)\b([^>]*)>/g)) {
    const attributes = {};
    for (const attr of match[2].matchAll(/([\w-]+)(?:="([^"]*)")?/g)) attributes[attr[1]] = attr[2] || '';
    elements.push(new Element(match[1],attributes));
  }
  const events = {}, timers = [], errors = [], calls = [], listeners = {};
  const on = (key,callback) => { (listeners[key] ||= new Set()).add(callback); events[key] = () => { for (const cb of listeners[key]) cb(); }; };
  const off = (key,callback) => listeners[key]?.delete(callback);
  const doc = {hidden:false, addEventListener:(event,callback)=>on('doc:'+event,callback), removeEventListener:(event,callback)=>off('doc:'+event,callback), body: elements.find(e=>e.tagName === 'BODY'), getElementById: id => elements.find(e=>e.id === id), querySelectorAll: selector => elements.filter(e=>e.hasAttribute(selector.slice(1,-1))), createElement: tag => new Element(tag)};
  const context = {document:doc, crypto:{getRandomValues:bytes=>webcrypto.getRandomValues(bytes)}, fetch:async (...args) => {calls.push(args); return fetcher(...args);}, console:{error:(...args)=>errors.push(args)}, AbortController, Error, Date, URL, confirm:()=>true, setTimeout:(callback,ms)=> {timers.push({callback,ms});return timers.length;}, clearTimeout:id=>{if(timers[id-1])timers[id-1].cancelled=true;}, addEventListener:on, removeEventListener:off};
  vm.runInNewContext(source,context,{filename:'common.js'});
  return {doc,events,timers,errors,calls,settle: async()=> {for(let i=0;i<12;i++) await new Promise(resolve=>setImmediate(resolve));}};
}
const systemStatus = {device:{current_name:'LynxAir-TEST',pending_name:null,name_requires_reboot:false,device_id:'TEST'},app:{state:'running',pid:101,generation:1,last_exit:-1},system:{boot_id:'test-boot',uptime_seconds:12,kernel:'test kernel',firmware:'TEST DATA'},services:{},app_error:null};
const carlifeStatus = {uptime_ms:100,sections:{connection_ui:{state:'waiting'},carlife:{attached:false,state:'Waiting',video_frames:0},carlife_transport:{mode:'usb',tx_frames:0,rx_frames:0}},touch:[],rings:{},log_tail:'test log',protocol_tail:null};

test('name boundary: printable ASCII 1..32, nonblank; no silent trim',()=> {
  for (const name of ['A','LynxAir-ABCD','a'.repeat(32),' A ']) assert.equal(validName(name),true,name);
  for (const name of ['', ' ', 'a'.repeat(33), '中文', 'A\n', '\x7f', 'A\t']) assert.equal(validName(name),false,JSON.stringify(name));
});
test('POST uses the system control header and retains 202 accepted state',async()=> {
  let options;
  const result = await request('/system/api/reboot',{confirm:true},{fetcher:async(_,value)=>{options=value;return reply({accepted:true},202);}});
  assert.equal(result.status,202); assert.equal(options.headers['X-P2L-Control'],'1'); assert.equal(options.method,'POST'); assert.equal(options.body,'{"confirm":true}');
});
test('fetch failure, HTTP errors and malformed JSON propagate',async()=> {
  await assert.rejects(request('/x',undefined,{fetcher:async()=>{throw new Error('offline');}}),/offline/);
  await assert.rejects(request('/x',undefined,{fetcher:async()=>reply('unavailable',503)}),/HTTP 503/);
  await assert.rejects(request('/x',undefined,{fetcher:async()=>({ok:true,status:200,json:async()=>{throw new Error('invalid json');}})}),/invalid json/);
});
test('timeout aborts a stalled fetch and a stalled response body',async()=> {
  const stalled = (_,options) => new Promise((resolve,reject)=>options.signal.addEventListener('abort',()=>reject(new Error('aborted'))));
  await assert.rejects(request('/stalled',undefined,{fetcher:stalled,timeout:5}),/请求超时/);
  const stalledBody = async (_,options) => ({ok:true,status:200,json:()=>new Promise((resolve,reject)=>options.signal.addEventListener('abort',()=>reject(new Error('aborted body'))))});
  await assert.rejects(request('/body',undefined,{fetcher:stalledBody,timeout:5}),/请求超时/);
});
test('202 restart completes only after generation/PID and running state change',async()=> {
  assert.equal(completed('restart',systemStatus,systemStatus),false);
  const after = {...systemStatus,app:{...systemStatus.app,generation:2}};
  assert.equal(completed('restart',systemStatus,after),true);
  assert.equal(completed('reboot',systemStatus,systemStatus),false);
  assert.equal(completed('reboot',systemStatus,{...systemStatus,system:{boot_id:'other'}}),true);
  let count = 0;
  assert.equal(await waitForAction('restart',systemStatus,{read:async()=>++count===1?systemStatus:after,sleep:async()=>{},attempts:2}),after);
  await assert.rejects(waitForAction('restart',systemStatus,{read:async()=>systemStatus,sleep:async()=>{},attempts:2}),/尚未确认完成/);
});
test('unavailable app, busy action, missing config and detached HU disable correct buttons',()=> {
  const normal = new Element('button'), hardware = new Element('button',{'data-hardware':''}), save = new Element('button',{id:'save-config'});
  const buttons=[normal,hardware,save];
  updateDisabled(buttons,{available:false}); assert.ok(buttons.every(b=>b.disabled));
  updateDisabled(buttons,{available:true,hardware:false,config:false}); assert.equal(normal.disabled,false); assert.equal(hardware.disabled,true); assert.equal(save.disabled,true);
  updateDisabled(buttons,{available:true,busy:true}); assert.ok(buttons.every(b=>b.disabled));
});
test('one confirmation; cancel performs no operation; confirm performs exactly one',async()=> {
  let asks=0,actions=0;
  assert.equal(await confirmedAction('delete',async()=>actions++,()=>{asks++;return false;}),false);
  assert.equal(actions,0); assert.equal(asks,1);
  assert.equal(await confirmedAction('delete',async()=>actions++,()=>{asks++;return true;}),true);
  assert.equal(actions,1); assert.equal(asks,2);
});
test('unknown or unavailable app state never implies running or crashed',()=> {
  assert.equal(appLabel(null)[0],'状态不可用'); assert.equal(appLabel({state:'waiting_network'})[0],'等待系统网络就绪'); assert.match(appLabel({state:'other'})[0],/other/);
});
test('system page loads independently: zero CarLife requests, offline disables controls',async()=> {
  const harness=pageHarness('system',async url=>{assert.equal(url,'/system/api/status');return reply(systemStatus);}); await harness.settle();
  assert.equal(harness.doc.getElementById('app-state').textContent,'正在运行');
  assert.equal(harness.doc.getElementById('save-name').disabled,false);
  assert.equal(harness.calls.length,1); harness.events.offline();
  assert.equal(harness.doc.getElementById('save-name').disabled,true); assert.match(harness.doc.getElementById('notice').textContent,/已断开/);
});
test('system fetch failure does not fabricate identity or healthy state',async()=> {
  const harness=pageHarness('system',async()=>{throw new Error('system offline');}); await harness.settle();
  assert.equal(harness.doc.getElementById('app-state').textContent,'无法读取当前状态'); assert.equal(harness.doc.getElementById('device-id').textContent,''); assert.equal(harness.doc.getElementById('save-name').disabled,true); assert.equal(harness.errors.length,1);
});
test('CarLife offline renders system last snapshot with stale label and disabled app actions',async()=> {
  const harness=pageHarness('carlife',async url=>url==='/system/api/status'?reply({...systemStatus,carlife_snapshot:{status:carlifeStatus,updated_monotonic_ms:1000}}):reply('app offline',503)); await harness.settle();
  assert.match(harness.doc.getElementById('carlife-updated').textContent,/陈旧快照/); assert.equal(harness.doc.getElementById('duplex').disabled,true); assert.equal(harness.doc.getElementById('config-fields').disabled,true); assert.equal(harness.doc.getElementById('app-disabled-reason').hidden,false);
  assert.ok(harness.errors.length>0); assert.equal(harness.calls.some(([url])=>url==='/carlife/api/config'),false);
});
test('CarLife live response does not enable detached hardware, then failure preserves dated data',async()=> {
  let offline=false;
  const harness=pageHarness('carlife',async url=>{
    if (url==='/system/api/status')return reply(systemStatus);
    if(url==='/carlife/api/config')return reply({},503);
    if(offline)throw new Error('connection lost');
    return reply(carlifeStatus);
  }); await harness.settle();
  assert.equal(harness.doc.getElementById('video-frames').textContent,'0'); assert.equal(harness.doc.getElementById('duplex').disabled,true); assert.match(harness.doc.getElementById('phone-state').textContent,/等待手机连接/);
  offline=true; const timer=harness.timers.find(t=>t.ms===2000); assert.ok(timer); await timer.callback(); await harness.settle();
  assert.match(harness.doc.getElementById('carlife-updated').textContent,/陈旧数据/); assert.equal(harness.doc.getElementById('video-frames').textContent,'0');
});
test('OpenLife status uses video rejections, adapter samples and HID, with no invented counts',async()=> {
  const sections = {
    connection_ui:{state:'phone'},
    carlife:{attached:true,state:'Streaming',video_frames:123,video_queued_fps:29.5},
    video_queue:{rejected:7,awaiting_idr:true},
    audio_Media:{samples:4096,dropped_samples:0},
    hid:{code:42}
  };
  const h = pageHarness('carlife',async url=>{
    if (url==='/system/api/status') return reply(systemStatus);
    if (url==='/carlife/api/config') return reply(require('./config-fixture.cjs'));
    if (url==='/carlife/api/status') return reply({...carlifeStatus,debug_mode:true,sections});
    return reply({accepted:true});
  });
  await h.settle();
  const byId = h.doc.getElementById;
  assert.match(byId('phone-state').textContent,/投屏通道已打开/);
  assert.equal(byId('video-rejected').textContent,'7');
  assert.equal(byId('video-idr').textContent,'是');
  assert.equal(byId('debug-mode').textContent,'开启');
  assert.equal(byId('video-expired'),undefined);
  assert.deepEqual(JSON.parse(byId('keys').textContent),sections.hid);
  const media = byId('audio-metrics').children[0];
  assert.match(media.children[0].textContent,/提交 \/ 丢弃样本/);
  assert.equal(media.children[1].textContent,'4096 / 0');
  for (const id of ['duplex','hud']) await byId(id).click();
  assert.deepEqual(h.calls.filter(([,o])=>o.method==='POST').map(([url])=>url),
    ['/carlife/api/diag/ch4_ch5_duplex','/carlife/api/diag/test_hud']);
  sections.video_queue = {expired:11};
  sections.connection_ui.state = 'pairing';
  await h.timers.find(t=>t.ms===2000).callback();
  assert.equal(byId('video-rejected').textContent,'未提供');
  assert.equal(byId('phone-state').textContent,'等待配对确认');
  assert.deepEqual(h.errors,[]);
});
test('app log selection shows live OpenLife errors and keeps supervisor logs while offline',async()=> {
  let offline=false;
  const h=pageHarness('diagnostics',async url=>{
    if(url==='/system/api/diagnostics/status')return reply({active:false,sources:[]});
    if(url==='/carlife/api/status')return offline ? reply('offline',503) : reply({log_tail:'ERROR openlife_md::session'});
    return reply('supervisor started');
  });
  await h.settle();
  assert.ok(!h.calls.some(([url])=>url==='/carlife/api/status'));
  const select=h.doc.getElementById('log-source'); select.value='app';
  await select.handlers.change();
  assert.match(h.doc.getElementById('key-errors').textContent,/openlife_md/);
  offline=true; await select.handlers.change();
  assert.match(h.doc.getElementById('raw-logs').textContent,/supervisor started[\s\S]*内存日志不可用/);
  assert.doesNotMatch(h.doc.getElementById('key-errors').textContent,/openlife_md/);
  assert.equal(h.errors.length,1);
});
test('external HTML-looking values stay literal text, diagnostic missing source is visible',async()=> {
  const payload='<img src=x onerror=alert(1)>';
  const harness=pageHarness('diagnostics',async url=>url==='/system/api/diagnostics/status'?reply({active:false,id:null,sources:[{name:payload,available:false,error:'file missing',truncated:true}]}):reply(`ERROR ${payload}`)); await harness.settle();
  const item=harness.doc.getElementById('sources').children[0]; assert.equal(item.children[0].textContent,payload); assert.match(item.children[1].textContent,/缺失.*已截断/); assert.equal(item.children[2].textContent,'file missing'); assert.match(harness.doc.getElementById('raw-logs').textContent,/<img/);
});
test('static contract: local shared assets, no inline scripts/state, unique IDs, no old bundle/reset/path editor',()=> {
  for(const page of ['system','carlife','diagnostics']) {
    const html=fs.readFileSync(path.join(assets,`${page}.html`),'utf8');
    assert.match(html,/<html lang="zh-CN">/); assert.match(html,/src="\/assets\/common.js"/); assert.match(html,/href="\/assets\/common.css"/);
    assert.doesNotMatch(html,/<script(?![^>]*src=)|\bon(click|change|load|error)=|data-path="persist_dir"|carlife\/api\/diag\/bundle|carlife\/api\/factory-reset/);
    assert.doesNotMatch(html,/<(?:script|link|img)[^>]+(?:src|href)="https?:/);
    const ids=Array.from(html.matchAll(/\bid="([^"]+)"/g),m=>m[1]); assert.equal(new Set(ids).size,ids.length);
  }
  assert.doesNotMatch(source,/innerHTML|insertAdjacentHTML|document\.write|localStorage/);
});

test('actual restart button remains busy after 202 until next running generation is observed',async()=> {
  let reads=0;
  const harness=pageHarness('system',async (url,options)=>{
    if(options?.method==='POST')return reply({accepted:true},202);
    reads++;
    return reply(reads===1?systemStatus:{...systemStatus,app:{...systemStatus.app,generation:2}});
  });await harness.settle();
  const button=harness.doc.querySelectorAll('[data-system-action]').find(e=>e.dataset.systemAction==='restart');
  const operation=button.click();await harness.settle();
  assert.equal(button.disabled,true);assert.match(harness.doc.getElementById('notice').textContent,/正在核对/);assert.equal(reads,1);
  const timer=harness.timers.find(t=>t.ms===1500);assert.ok(timer);timer.callback();await operation;
  assert.equal(reads,2);assert.equal(button.disabled,false);assert.match(harness.doc.getElementById('notice').textContent,/已确认操作/);
});
test('actual name form rejects Unicode and sends exact valid ASCII without changing current label',async()=> {
  const harness=pageHarness('system',async (url,options)=>options?.method==='POST'?reply({...systemStatus.device,pending_name:' My Car ',name_requires_reboot:true}):reply(systemStatus));await harness.settle();
  const input=harness.doc.getElementById('device-name'),form=harness.doc.getElementById('name-form');
  input.value='测试';await form.handlers.submit({preventDefault(){}});assert.match(input.validity,/ASCII/);assert.equal(harness.calls.length,1);
  input.value=' My Car ';await form.handlers.submit({preventDefault(){}});
  assert.equal(JSON.parse(harness.calls[1][1].body).name,' My Car ');assert.equal(harness.doc.getElementById('current-name').textContent,'LynxAir-TEST');assert.match(harness.doc.getElementById('name-pending').textContent,/下次启动/);
});
test('Wi-Fi change checks both fields and saves exactly once without rebooting',async()=> {
  let finish;
  const h=pageHarness('system',async(url,options)=>options.method==='POST'
    ? new Promise(resolve=>{finish=resolve;}) : reply({...systemStatus,app:{state:'stopped'}}));
  await h.settle();
  const field=h.doc.getElementById('wifi-password'), confirm=h.doc.getElementById('wifi-confirm');
  const submit=()=>h.doc.getElementById('wifi-form').handlers.submit({preventDefault(){}});
  assert.equal(field.type,'password'); assert.equal(confirm.type,'password');
  // Preserve overlong pastes for validation instead of silently truncating both fields.
  assert.equal(field.hasAttribute('maxlength'),false); assert.equal(confirm.hasAttribute('maxlength'),false);
  assert.equal(field.disabled,false); assert.equal(field.value,'');
  for (const invalid of ['1234567',' '.repeat(8),'中文测试密码','abc\n12345','A'.repeat(64)]) {
    field.value=confirm.value=invalid; field.handlers.input(); await submit();
    assert.match(field.validity,/ASCII/);
  }
  const password=' A#="\\$ ';
  field.value=password; field.handlers.input(); await submit();
  assert.match(confirm.validity,/不一致/);
  assert.equal(h.calls.length,1);
  confirm.value=password; confirm.handlers.input();
  const saving=submit(); await submit();
  assert.equal(field.disabled,true); assert.equal(h.calls.length,2);
  assert.equal(h.calls[1][0],'/system/api/wifi-password');
  assert.deepEqual(JSON.parse(h.calls[1][1].body),{password});
  finish(reply({ok:true})); await saving;
  assert.equal(field.value,''); assert.equal(confirm.value,''); assert.equal(field.disabled,false);
  assert.equal(h.calls.length,2);
  assert.match(h.doc.getElementById('notice').textContent,/下次启动设备/);
});
test('failed Wi-Fi change keeps the inputs available for retry',async()=> {
  const h=pageHarness('system',async(url,options)=>options.method==='POST'?reply('save failed',503):reply(systemStatus));
  await h.settle();
  const field=h.doc.getElementById('wifi-password');
  field.value=h.doc.getElementById('wifi-confirm').value='private-sentinel';
  await h.doc.getElementById('wifi-form').handlers.submit({preventDefault(){}});
  const notice=h.doc.getElementById('notice').textContent;
  assert.match(notice,/保存热点密码失败/); assert.doesNotMatch(notice,/private-sentinel/);
  assert.equal(field.disabled,false); assert.equal(field.value,'private-sentinel');
  assert.equal(h.errors.length,1);
});
test('202 collection start prevents duplicates and confirms actual active status before success',async()=> {
  let posted=false;
  const harness=pageHarness('diagnostics',async (url,options)=>{
    if(options?.method==='POST'){posted=true;return reply({accepted:true},202);}
    if(url==='/system/api/diagnostics/status')return reply({active:posted,detailed:false,id:posted?'session-1':null,sources:[]});
    return reply('');
  });await harness.settle();
  const button=harness.doc.querySelectorAll('[data-collection]').find(e=>e.dataset.collection==='normal');
  const operation=button.click();await harness.settle();
  assert.match(harness.doc.getElementById('notice').textContent,/正在等待读回/);assert.equal(button.disabled,true);
  await button.click();assert.equal(harness.calls.filter(([,o])=>o?.method==='POST').length,1);
  const timer=harness.timers.find(t=>t.ms===1000);assert.ok(timer);timer.callback();await operation;
  assert.match(harness.doc.getElementById('notice').textContent,/已确认临时采集开始/);assert.equal(harness.doc.getElementById('collection-id').textContent,'session-1');
});
test('malformed external collection status shows unavailable instead of idle',async()=> {
  const harness=pageHarness('diagnostics',async url=>url==='/system/api/diagnostics/status'?reply({active:null}):reply(''));await harness.settle();
  assert.equal(harness.doc.getElementById('collection-state').textContent,'无法确认采集状态');assert.equal(harness.doc.getElementById('mark').disabled,true);assert.ok(harness.errors.length>0);
});


test('visible polling stops timers while hidden and resumes once, pagehide releases schedule',async()=> {
  const document=new EventTarget(); document.hidden=true;
  const events=new EventTarget(), pending=new Map(); let id=0,calls=0;
  const timers={setTimeout:callback=>{pending.set(++id,callback);return id;},clearTimeout:key=>pending.delete(key)};
  const stop=visiblePolling(async()=>{calls++;},100,{document,events,timers});
  await Promise.resolve(); assert.equal(calls,0); assert.equal(pending.size,0);
  document.hidden=false;document.dispatchEvent(new Event('visibilitychange'));
  await Promise.resolve();await Promise.resolve();
  assert.equal(calls,1);assert.equal(pending.size,1);
  document.hidden=true;document.dispatchEvent(new Event('visibilitychange'));
  assert.equal(pending.size,0);assert.equal(calls,1);
  document.hidden=false;document.dispatchEvent(new Event('visibilitychange'));
  await Promise.resolve();await Promise.resolve();assert.equal(calls,2);
  events.dispatchEvent(new Event('pagehide'));assert.equal(pending.size,0);
  stop();events.dispatchEvent(new Event('pageshow'));assert.equal(calls,2);
});
test('hiding a live page aborts its outstanding HTTP request without scheduling another',async()=> {
  let aborted=0;
  const harness=pageHarness('system',(_,options)=>new Promise((resolve,reject)=>options.signal.addEventListener('abort',()=>{aborted++;reject(new Error('hidden page'));})));
  assert.equal(harness.calls.length,1);
  harness.doc.hidden=true;harness.events['doc:visibilitychange']();
  await harness.settle();assert.equal(aborted,1);assert.equal(harness.calls.length,1);
  assert.equal(harness.timers.filter(timer=>!timer.cancelled).length,0);
});


test('hiding after a 202 collection response cancels the confirmation delay and all further reads',async()=> {
  const harness=pageHarness('diagnostics',async(url,options)=>options?.method==='POST'?reply({accepted:true},202):url==='/system/api/diagnostics/status'?reply({active:false,detailed:false,id:null,sources:[]}):reply(''));
  await harness.settle();
  const button=harness.doc.querySelectorAll('[data-collection]').find(e=>e.dataset.collection==='normal');
  const operation=button.click();await harness.settle();
  const count=harness.calls.length;
  assert.ok(harness.timers.some(timer=>timer.ms===1000&&!timer.cancelled));
  harness.doc.hidden=true;harness.events['doc:visibilitychange']();harness.events.pagehide();
  await operation;
  assert.equal(harness.calls.length,count);
  assert.match(harness.doc.getElementById('notice').textContent,/页面已暂停/);
  assert.equal(harness.timers.filter(timer=>!timer.cancelled).length,0);
});


test('explicit bundle download tries fresh app data but still downloads with the app offline',async()=> {
  const harness=pageHarness('diagnostics',async url=>{
    if(url==='/system/api/diagnostics/status')return reply({active:false,detailed:false,sources:[]});
    if(url==='/carlife/api/status')throw new Error('app offline');
    if(url==='/system/api/diagnostics/bundle.tar.gz')return {ok:true,status:200,blob:async()=>new Blob(['fixture archive'])};
    return reply('');
  });await harness.settle();
  assert.equal(harness.calls.filter(([url])=>url.startsWith('/carlife/')).length,0);
  await harness.doc.getElementById('download-bundle').click();
  const urls=harness.calls.map(([url])=>url);
  assert.ok(urls.indexOf('/carlife/api/status')<urls.indexOf('/system/api/diagnostics/bundle.tar.gz'));
  assert.match(harness.doc.getElementById('notice').textContent,/已收到系统诊断包/);
  // Release the download Blob after the simulated browser has accepted it.
  for(const timer of harness.timers.filter(timer=>timer.ms===60000))timer.callback();
});

test('duplex calls can be selected and saved without changing Siri or other settings',async()=> {
  const html = fs.readFileSync(path.join(assets,'carlife.html'),'utf8');
  const select = html.match(/<select data-path="telephony_mode"[^>]*>(.*?)<\/select>/s);
  assert.deepEqual(Array.from(select[1].matchAll(/<option value="([^"]+)">([^<]+)/g),m=>m.slice(1)),[
    ['auto','自动（跟随车机）'],
    ['duplex_ch5','CH5 VR 全双工'],
    ['duplex_ch3_ch5','CH3 MEDIA + CH5 MIC'],
    ['duplex_ch4_ch5','CH4 TTS + CH5 MIC'],
    ['downlink_only','CH4 TTS 仅下行'],
    ['muted','静音']
  ]);
  const saved = {...require('./config-fixture.cjs'),telephony_mode:'downlink_only'};
  const harness = pageHarness('carlife',async(url,options)=>{
    if (url==='/system/api/status') return reply(systemStatus);
    if (url==='/carlife/api/status') return reply(carlifeStatus);
    assert.equal(url,'/carlife/api/config');
    return options.method==='POST' ? reply({config:JSON.parse(options.body),requires_restart:true}) : reply(saved);
  });
  await harness.settle();
  const field = harness.doc.querySelectorAll('[data-path]').find(input=>input.dataset.path==='telephony_mode');
  assert.equal(field.value,'downlink_only');
  const form = harness.doc.getElementById('config-form');
  const fields = Object.fromEntries(harness.doc.querySelectorAll('[data-path]').map(input=>[input.dataset.path,input]));
  assert.equal(fields['playback.media_buffer_ms'],undefined);
  assert.equal(fields.nav_hangover_ms,undefined);
  const start = fields['playback.telephony_start_ms'];
  assert.equal(Number(start.max),80);
  fields['playback.voice_buffer_ms'].value = '40';
  form.handlers.input();
  for (const role of ['telephony','nav','speech']) assert.equal(Number(fields[`playback.${role}_start_ms`].max),40);
  for (const [mode,limit] of [['duplex_ch3_ch5',600],['duplex_ch5',40],['duplex_ch4_ch5',40]]) {
    fields['playback.voice_buffer_ms'].value = '40';
    field.value = mode;
    form.handlers.input();
    assert.equal(Number(start.max),limit);
    const help = harness.doc.getElementById('telephony-help').textContent;
    assert.match(help,/CH5 MIC 收音/);
    assert.ok(help.startsWith({duplex_ch3_ch5:'CH3 MEDIA',duplex_ch4_ch5:'CH4 TTS',duplex_ch5:'CH5 VR'}[mode]));
    fields['playback.voice_buffer_ms'].value = '80';
    form.handlers.input();
    const before = harness.calls.length;
    await form.handlers.submit({preventDefault(){}});
    const posts = harness.calls.slice(before).filter(([,options])=>options.method==='POST');
    assert.equal(posts.length,1);
    assert.deepEqual(JSON.parse(posts[0][1].body),{...saved,telephony_mode:mode});
    assert.equal(field.value,mode);
  }
  assert.deepEqual(harness.errors,[]);
});

test('a saved override leaves the live automatic call unchanged until the next call',async()=> {
  let call = {mode:'downlink_only',overridden:false};
  const harness = pageHarness('carlife',async(url,options)=>{
    if (url==='/system/api/status') return reply(systemStatus);
    if (url==='/carlife/api/status') return reply({...carlifeStatus,sections:{call}});
    assert.equal(url,'/carlife/api/config');
    return options.method==='POST' ? reply({config:JSON.parse(options.body),requires_restart:false}) :
      reply({...require('./config-fixture.cjs'),telephony_mode:'auto'});
  });
  await harness.settle();
  const byId = harness.doc.getElementById;
  const poll = harness.timers.find(timer=>timer.ms===2000).callback;
  assert.equal(byId('call-active').textContent,'CH4 TTS 仅下行（自动）');
  assert.equal(byId('call-saved').textContent,'自动（跟随车机）');
  const field = harness.doc.querySelectorAll('[data-path]').find(input=>input.dataset.path==='telephony_mode');
  field.value = 'duplex_ch3_ch5';
  await byId('config-form').handlers.submit({preventDefault(){}});
  assert.match(byId('notice').textContent,/下次通话生效/);
  assert.doesNotMatch(byId('notice').textContent,/重启/);
  assert.equal(byId('call-saved').textContent,'CH3 MEDIA + CH5 MIC');
  assert.equal(byId('call-active').textContent,'CH4 TTS 仅下行（自动）');
  call = null;
  await poll();
  assert.equal(byId('call-active').textContent,'未在通话');
  call = {mode:'duplex_ch3_ch5',overridden:true};
  await poll();
  assert.equal(byId('call-active').textContent,'CH3 MEDIA + CH5 MIC（手动）');
  harness.events.offline();
  assert.equal(byId('call-active').textContent,'无法确认');
  assert.deepEqual(harness.errors,[]);
});

test('Siri selection saves the full configuration and reports the live channel independently',async()=> {
  const html = fs.readFileSync(path.join(assets,'carlife.html'),'utf8');
  const select = html.match(/<select data-path="siri_reply_channel"[^>]*>(.*?)<\/select>/s);
  const labels = {auto:'自动（跟随车型）',ch5:'CH5 VR 半双工',ch4:'CH5 → CH4 TTS 半双工',ch5_duplex:'CH5 VR 全双工'};
  assert.deepEqual(Array.from(select[1].matchAll(/<option value="([^"]+)">([^<]+)/g),m=>m.slice(1)),Object.entries(labels));
  assert.ok(select.index < html.indexOf('<details'));

  assert.match(html,/重启主程序.*生效/);
  for (const [active,next] of [['auto','ch4'],['ch4','ch5_duplex'],['ch5_duplex','ch5'],['ch5','auto']]) {
    const saved = {...require('./config-fixture.cjs'),siri_reply_channel:active,ssid:'test-network',telephony_mode:'muted'};
    let live = active;
    const harness = pageHarness('carlife',async(url,options)=>{
      if (url==='/system/api/status') return reply(systemStatus);
      if (url==='/carlife/api/status') return reply({...carlifeStatus,sections:{configuration:{applied_siri_reply_channel:live}}});
      assert.equal(url,'/carlife/api/config');
      return options.method==='POST' ? reply({config:JSON.parse(options.body),requires_restart:true}) : reply(saved);
    });
    await harness.settle();
    const byId = harness.doc.getElementById;
    const field = harness.doc.querySelectorAll('[data-path]').find(input=>input.dataset.path==='siri_reply_channel');
    assert.equal(byId('config-fields').disabled,false);
    assert.equal(field.value,active);
    field.value = next;
    byId('config-form').handlers.input();
    assert.match(byId('siri-help').textContent,{
      auto:/默认跟随车型.*通用和本田.*CH4 TTS 半双工/,
      ch5:/先用 CH5 MIC 收音，再用 CH5 VR 回复/,
      ch4:/CH5 MIC 收音.*CH4 TTS 回复/,
      ch5_duplex:/CH5 VR 回复时可同时用 CH5 MIC 收音/
    }[next]);
    if (next !== 'auto') assert.doesNotMatch(byId('siri-help').textContent,/默认/);
    assert.equal(byId('siri-saved').textContent,labels[active]);
    await byId('config-form').handlers.submit({preventDefault(){}});
    const posts = harness.calls.filter(([,options])=>options.method==='POST');
    assert.equal(posts.length,1);
    assert.deepEqual(JSON.parse(posts[0][1].body),{...saved,siri_reply_channel:next});
    assert.match(byId('notice').textContent,/已保存.*重启主程序/);
    assert.equal(byId('siri-saved').textContent,labels[next]);
    assert.equal(byId('siri-applied').textContent,labels[active]);
    live = next;
    await harness.timers.find(timer=>timer.ms===2000).callback();
    assert.equal(byId('siri-applied').textContent,labels[next]);
    assert.deepEqual(harness.errors,[]);
    harness.events.offline();
    assert.equal(byId('siri-applied').textContent,'无法确认');
  }
});

test('a pending or failed Siri save never displays the edit as saved or applied',async()=> {
  let status = 202;
  const harness = pageHarness('carlife',async(url,options)=>{
    if (url==='/system/api/status') return reply(systemStatus);
    if (url==='/carlife/api/status') return reply({...carlifeStatus,sections:{configuration:{applied_siri_reply_channel:'ch5'}}});
    return options.method==='POST' ? reply({},status) : reply(require('./config-fixture.cjs'));
  });
  await harness.settle();
  const byId = harness.doc.getElementById;
  harness.doc.querySelectorAll('[data-path]').find(input=>input.dataset.path==='siri_reply_channel').value='ch5';
  for (status of [202,500]) {
    await byId('config-form').handlers.submit({preventDefault(){}});
    assert.match(byId('notice').textContent,status===202 ? /尚未确认/ : /保存配置失败/);
    assert.equal(byId('siri-saved').textContent,'CH5 → CH4 TTS 半双工');
    assert.equal(byId('siri-applied').textContent,'CH5 VR 半双工');
    assert.equal(byId('save-config').disabled,false);
  }
  assert.equal(harness.errors.length,1);
});

test('raw handshake downloads on explicit click only, independent of recording and HU attachment',async()=>{
  const path = '/carlife/api/diag/hu-sample.json';
  const h = pageHarness('carlife',async url=>{
    if (url==='/system/api/status') return reply(systemStatus);
    if (url==='/carlife/api/status') return reply(carlifeStatus);
    if (url===path) return {ok:true,status:200,blob:async()=>new Blob(['{}'])};
    return reply({},503);
  });
  await h.settle();
  assert.equal(h.calls.some(([url])=>url===path),false);
  const button=h.doc.getElementById('hu-sample');
  assert.equal(button.disabled,false);
  await button.click();
  const posts=h.calls.filter(([url])=>url===path);
  assert.equal(posts.length,1);
  assert.equal(posts[0][1].method,'POST');
  assert.equal(posts[0][1].headers['X-P2L-Control'],'1');
  assert.equal(h.doc.body.children.at(-1).download,'hu-sample.json');
  for(const timer of h.timers.filter(t=>t.ms===60000))timer.callback();
});

const probePath = '/carlife/api/diag/ch4_ch5_duplex';
async function hardwareHarness(diagnostic) {
  const h = pageHarness('carlife',async(url,options)=>{
    if (url==='/system/api/status') return reply(systemStatus);
    if (url==='/carlife/api/config') return reply(require('./config-fixture.cjs'));
    if (url==='/carlife/api/status') return reply({...carlifeStatus,sections:{carlife:{attached:true}}});
    return diagnostic(url,options);
  });
  await h.settle();
  return h;
}
function probeResult(phases) {
  return {mode:'media_mic',tone_hz:1000,tone_ms:3000,queued_packets:150,written_packets:149,peer_playback_confirmed:false,phases};
}
function phase(rms) {
  return {phase:'media_mic',observation_ms:1234,last_pcm_ms:rms===null?null:1200,ch5_packets:rms===null?0:32,ch5_bytes:rms===null?0:20480,ch5_rms_s16:rms};
}
test('media and mic test shows CH5 measurements and leaves playback judgement to the listener',async()=>{
  const results = [
    [null,/CH5 0 包 \/ 0 字节\nRMS —（无包）\n最后一包 PCM · —/],
    [0,/RMS 0（样本全零）/],
    [4.25001234,/RMS 4\.25（有非零样本）/],
    [0.001,/RMS 0\.001（有非零样本）/]
  ];
  let data;
  const h = await hardwareHarness(()=>reply(data));
  const byId = h.doc.getElementById;
  assert.deepEqual(h.doc.querySelectorAll('[data-probe]').map(button=>button.dataset.probe),['media_mic']);
  const probeIds = new Set();
  for (const [rms,expected] of results) {
    data = probeResult([phase(rms)]);
    await byId('media-mic').click();
    const [url,options] = h.calls.at(-1);
    assert.equal(url,probePath);
    assert.equal(options.method,'POST');
    assert.equal(options.headers['X-P2L-Control'],'1');
    const body = JSON.parse(options.body);
    assert.deepEqual(body,{mode:data.mode,probe_id:body.probe_id});
    assert.match(body.probe_id,/^[a-f0-9]{32}$/);
    assert.equal(probeIds.has(body.probe_id),false);
    probeIds.add(body.probe_id);
    const summary = byId('hardware-result').textContent;
    assert.match(summary,expected);
    assert.match(summary,/CH3 媒体与 CH5 收音 · 观察 1234 ms/);
    if (rms!==null) {
      assert.match(summary,/CH5 32 包 \/ 20480 字节/);
      assert.match(summary,/最后一包 PCM · 距本阶段开始 1200 ms/);
    }
    assert.match(summary,/CH3 测试音 1000 Hz · 3000 ms.*已入队 150 包，已写出 149 包.*以车内试听为准/s);
    assert.deepEqual(JSON.parse(byId('hardware-raw').textContent),data);
    assert.equal(byId('cancel-probe').hidden,true);
  }
  assert.deepEqual(h.errors,[]);
});
test('stop is exclusive to probes, retries failed requests and waits for the original 409',async()=>{
  let finish,stops=0;
  const h = await hardwareHarness((url,options)=>{
    if (JSON.parse(options.body).mode==='cancel') return ++stops===1 ? reply('busy',503) : reply({stop_requested:true});
    return new Promise(resolve=>{finish=resolve;});
  });
  const byId=h.doc.getElementById, stop=byId('cancel-probe');
  assert.equal(stop.hidden,true);
  const pending=byId('media-mic').click();
  await h.timers.find(t=>t.ms===2000).callback();
  assert.equal(stop.hidden,false);
  assert.equal(stop.disabled,false);
  assert.ok(h.doc.querySelectorAll('[data-app]').every(button=>button.disabled));
  await byId('duplex').click();
  await byId('media-mic').click();
  await stop.click();
  assert.match(byId('hardware-result').textContent,/停止请求失败.*503/s);
  assert.equal(stop.disabled,false);
  const retry=stop.click();
  assert.equal(stop.disabled,true);
  await stop.click();
  await retry;
  assert.match(byId('hardware-result').textContent,/已请求停止.*等待/);
  assert.equal(byId('record').disabled,true);
  const calls=h.calls.filter(([url])=>url===probePath);
  const {probe_id}=JSON.parse(calls[0][1].body);
  assert.match(probe_id,/^[a-f0-9]{32}$/);
  assert.deepEqual(calls.map(([,o])=>JSON.parse(o.body)),[{mode:'media_mic',probe_id},{mode:'cancel',probe_id},{mode:'cancel',probe_id}]);
  assert.ok(calls.every(([,o])=>o.method==='POST'&&o.headers['X-P2L-Control']==='1'));
  assert.equal(calls[0][1].signal.aborted,false);
  finish(reply('probe interrupted',409));
  await pending;
  assert.equal(stop.hidden,true);
  assert.match(byId('hardware-result').textContent,/测试已中断/);
  assert.match(byId('hardware-raw').textContent,/probe interrupted/);
  assert.equal(byId('record').disabled,false);
  assert.equal(h.errors.length,2);
});
test('two pages starting the same mode send distinct IDs and stop only their own run',async()=>{
  const [first,second]=await Promise.all([0,1].map(()=>hardwareHarness((url,options)=>{
    if (JSON.parse(options.body).mode==='cancel') return reply('stale probe',409);
    return reply('audio busy',409);
  })));
  const starts=[first,second].map(h=>h.doc.getElementById('media-mic').click());
  const stops=[first,second].map(h=>h.doc.getElementById('cancel-probe').click());
  await Promise.all([...starts,...stops]);
  const ids=[first,second].map(h=>{
    const [start,stop]=h.calls.filter(([url])=>url===probePath).map(([,options])=>JSON.parse(options.body));
    assert.deepEqual(stop,{mode:'cancel',probe_id:start.probe_id});
    assert.match(h.doc.getElementById('hardware-result').textContent,/测试失败.*audio busy/s);
    return start.probe_id;
  });
  assert.notEqual(ids[0],ids[1]);
});
test('an unconfirmed stop never masks the original failure, even when the stop response arrives last',async()=>{
  for (const response of [reply('stale probe',409),reply({stop_requested:false}),reply({}),reply({stop_requested:true},202)]) {
    let acknowledge;
    const h=await hardwareHarness((url,options)=>JSON.parse(options.body).mode==='cancel'
      ? new Promise(resolve=>{acknowledge=resolve;}) : reply('CH5 unavailable',409));
    const byId=h.doc.getElementById;
    const pending=byId('media-mic').click();
    const stop=byId('cancel-probe').click();
    await h.settle();
    acknowledge(response);
    await Promise.all([pending,stop]);
    assert.match(byId('hardware-result').textContent,/测试失败.*CH5 unavailable/s);
    assert.doesNotMatch(byId('hardware-result').textContent,/已中断/);
    assert.equal(h.errors.length,2);
  }
});
test('a late stop acknowledgement cannot overwrite the result or affect the next test',async()=>{
  let finish,acknowledge;
  const h = await hardwareHarness((url,options)=>new Promise(resolve=>{
    if (JSON.parse(options.body).mode==='cancel') acknowledge=resolve;
    else finish=resolve;
  }));
  const byId=h.doc.getElementById;
  const pending=byId('media-mic').click();
  const stop=byId('cancel-probe').click();
  finish(reply(probeResult([phase(33)])));
  await h.settle();
  assert.equal(byId('cancel-probe').hidden,true);
  assert.equal(byId('media-mic').disabled,true);
  acknowledge(reply({stop_requested:true}));
  await Promise.all([pending,stop]);
  assert.match(byId('hardware-result').textContent,/RMS 33/);
  assert.equal(byId('media-mic').disabled,false);
});
test('probe conflicts and invalid statistics are visible and never reported as silence or cancellation',async()=>{
  let response;
  const h=await hardwareHarness(()=>response);
  const byId=h.doc.getElementById;
  for (response of [reply('busy',409),reply(probeResult([])),reply(probeResult([phase('0')]))]) {
    await byId('media-mic').click();
    assert.match(byId('hardware-result').textContent,/测试失败/);
    assert.doesNotMatch(byId('hardware-result').textContent,/已中断|样本全零|无包/);
    assert.equal(byId('cancel-probe').hidden,true);
    assert.equal(byId('media-mic').disabled,false);
  }
  assert.equal(h.errors.length,3);
});
test('original duplex and HUD keep empty POST bodies, recording still downloads WAV without a stop button',async()=>{
  const h=await hardwareHarness(url=>url.endsWith('.wav') ? {ok:true,status:200,blob:async()=>new Blob(['RIFF'])} : reply({}));
  const byId=h.doc.getElementById;
  for (const id of ['duplex','hud','record','recover-main-audio','borrow-main-audio']) {
    const pending=byId(id).click();
    assert.equal(byId('cancel-probe').hidden,true);
    await pending;
  }
  assert.deepEqual(h.calls.slice(-5).map(([url,o])=>[url,o.method,o.body]),[
    [probePath,'POST','{}'],['/carlife/api/diag/test_hud','POST','{}'],['/carlife/api/diag/record_ch5.wav',undefined,undefined],['/carlife/api/diag/recover_main_audio','POST','{"mode":"take"}'],['/carlife/api/diag/recover_main_audio','POST','{"mode":"borrow"}']
  ]);
  assert.match(byId('hardware-result').textContent,/BorrowMainAudio/);
  assert.equal(h.doc.body.children.at(-1).download,'lynxair-ch5-5s.wav');
  for(const timer of h.timers.filter(t=>t.ms===60000))timer.callback();
  assert.deepEqual(h.errors,[]);
});

test('hangup recovery settings hot-reload without restart and last recovery status is displayed',async()=>{
  const base = require('./config-fixture.cjs');
  const recovery = {source:'hangup',mode:'borrow',delay_ms:1000,result:'ok',main_audio:'ControllerHas',error:null,at_ms:5000};
  const h = pageHarness('carlife',async(url,options)=>{
    if (url==='/system/api/status') return reply(systemStatus);
    if (url==='/carlife/api/status') return reply({...carlifeStatus,uptime_ms:12000,sections:{...carlifeStatus.sections,main_audio_recovery:recovery}});
    assert.equal(url,'/carlife/api/config');
    return options.method==='POST' ? reply({config:JSON.parse(options.body),requires_restart:false}) : reply(base);
  });
  await h.settle();
  const byId = h.doc.getElementById;
  assert.equal(byId('hangup-saved').textContent,'Borrow（借还） · 1000 ms');
  assert.match(byId('main-audio-recovery').textContent,/成功 \(ok\).*自动 \(hangup\).*borrow.*1000 ms/);
  assert.match(byId('main-audio-recovery-detail').textContent,/ControllerHas.*启动后 5\.0 秒（7 秒前）/);
  const fields = Object.fromEntries(h.doc.querySelectorAll('[data-path]').map(input=>[input.dataset.path,input]));
  fields['hangup_recovery.mode'].value = 'take';
  fields['hangup_recovery.delay_ms'].value = '1500';
  byId('config-form').handlers.input();
  assert.match(byId('hangup-help').textContent,/TakeMainAudio/);
  await byId('config-form').handlers.submit({preventDefault(){}});
  const post = h.calls.find(([,o])=>o?.method==='POST');
  assert.deepEqual(JSON.parse(post[1].body).hangup_recovery,{mode:'take',delay_ms:1500});
  assert.equal(byId('hangup-saved').textContent,'Take（抢占后释放） · 1500 ms');
  assert.match(byId('notice').textContent,/立即热生效/);
  assert.doesNotMatch(byId('notice').textContent,/重启/);
  assert.deepEqual(h.errors,[]);
});
