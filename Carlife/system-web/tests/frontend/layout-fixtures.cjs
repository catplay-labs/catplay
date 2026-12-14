'use strict';
// Generates isolated file:// fixtures only. These values never ship in assets/.
const fs = require('node:fs');
const path = require('node:path');
const assets = path.resolve(__dirname,'../../assets');
const output = path.resolve(process.argv[2] || '/tmp/lynxair-layout-fixtures');
fs.mkdirSync(output,{recursive:true});
const css = fs.readFileSync(path.join(assets,'common.css'),'utf8');
const js = fs.readFileSync(path.join(assets,'common.js'),'utf8');
const status = {device:{device_id:'TEST-SID-0123456789ABCDEF',serial:'LynxAir-TEST-0123456789ABCDEF',hostname:'lynxair-test-0123456789abcdef',factory_mac:'02:00:00:00:AB:CD',default_name:'LynxAir-ABCD',current_name:'LynxAir-ABCD',pending_name:'My LynxAir',name_requires_reboot:true},app:{state:'running',pid:247,generation:3,last_exit:137},system:{uptime_seconds:744,boot_id:'TEST-boot-01234567-89ab-cdef',kernel:'Linux 5.4.61 · TEST FIXTURE',firmware:'布局测试固件（非生产）',memory:{available_kib:20480},storage:{persist_available_kib:680}},services:{wifi:{state:'running'}},app_error:null};
const business = {uptime_ms:700000,debug_mode:false,sections:{configuration:{applied_siri_reply_channel:'ch5'},connection_ui:{state:'phone'},carlife:{attached:true,state:'Streaming',video_frames:12480,video_queued_fps:29.8},carlife_transport:{mode:'usb',tx_frames:13008,rx_frames:46},video_queue:{rejected:12,awaiting_idr:false},microphone:{requested:false,start_written:false,queued_samples:0,silence_samples:320},audio_Media:{samples:1044000,dropped_samples:0},audio_Nav:{samples:12800,dropped_samples:0}},touch:[],rings:{log:{bytes:640}},log_tail:'TEST FIXTURE · no production logs',protocol_tail:null};
const config = require('./config-fixture.cjs');
const collection={active:true,id:'TEST-collection-003',detailed:true,started_ms:1797048000000,expires_ms:1797048600000,app_available:false,last_error:'主程序来源暂不可用（测试场景）',sources:[{name:'app',available:false,error:'connection refused（测试场景）',truncated:false},{name:'kernel',available:true,error:null,truncated:true},{name:'wifi',available:true,error:null,truncated:false},{name:'bluetooth',available:true,error:null,truncated:false}]};
const mock=`const TEST_FIXTURES=${JSON.stringify({status,business,config,collection})}; window.fetch=async function(url,options){if(options?.method==='POST')throw new Error('布局测试禁止写操作');let data;if(url==='/system/api/status')data=TEST_FIXTURES.status;else if(url==='/carlife/api/status')data=TEST_FIXTURES.business;else if(url==='/carlife/api/config')data=TEST_FIXTURES.config;else if(url==='/system/api/diagnostics/status')data=TEST_FIXTURES.collection;else if(url.startsWith('/system/api/logs'))return new Response('TEST FIXTURE\\nERROR app source unavailable — 示例错误\\nWARN kernel tail truncated',{status:200});else throw new Error('Unmocked fixture URL '+url);return new Response(JSON.stringify(data),{status:200,headers:{'Content-Type':'application/json'}});};`;
const audit=`setTimeout(()=>{const controls=[...document.querySelectorAll('button,input:not([type=checkbox]),select,nav a')].filter(e=>e.getBoundingClientRect().width>0);const undersized=controls.filter(e=>e.getBoundingClientRect().height<44).map(e=>({id:e.id,text:e.textContent,height:e.getBoundingClientRect().height}));const result={viewport:innerWidth,documentWidth:document.documentElement.scrollWidth,horizontalOverflow:document.documentElement.scrollWidth>innerWidth,undersized,controls:controls.length,fixture:true};const pre=document.createElement('pre');pre.id='layout-report';pre.textContent=JSON.stringify(result);document.querySelector('footer').append(pre);},400);`;
for(const scenario of ['system','carlife','diagnostics','carlife-offline']){
 const page = scenario === 'carlife-offline' ? 'carlife' : scenario;
 let html=fs.readFileSync(path.join(assets,`${page}.html`),'utf8');
 html=html.replace('<link rel="stylesheet" href="/assets/common.css">',`<style>${css}</style>`).replace('<script defer src="/assets/common.js"></script>','');
 html=html.replace('<main id="main">','<main id="main"><p class="notice" data-tone="warn">布局验证 · 全部为测试数据，不代表设备状态</p>');
 const offlineMock = scenario === 'carlife-offline' ? `TEST_FIXTURES.status.app.state='stopped';TEST_FIXTURES.status.carlife_snapshot={status:TEST_FIXTURES.business,updated_monotonic_ms:700000};const fixtureFetch=window.fetch;window.fetch=async(url,options)=>url==='/carlife/api/status'?new Response('TEST FIXTURE: app stopped',{status:503}):fixtureFetch(url,options);` : '';
 // Keep replacement tokens such as $& in minified JavaScript literal.
 html=html.replace('</body>',()=>`<script>${mock}${offlineMock}</script><script>${js}</script><script>${audit}</script></body>`);
 fs.writeFileSync(path.join(output,`${scenario}-fixture.html`),html);
}
console.log(output);
