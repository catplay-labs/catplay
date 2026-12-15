'use strict';
// Offline layout validation through the installed Edge binary's private pipe.
// No HTTP server, live device requests, preview tools or downloaded dependencies.
const {spawn} = require('node:child_process');
const fs = require('node:fs');
const path = require('node:path');
const os = require('node:os');
const {pathToFileURL} = require('node:url');
const assert = require('node:assert/strict');
async function main() {
  const output=path.resolve(process.argv[2]);
  const profile=fs.mkdtempSync(path.join(os.tmpdir(),'lynxair-layout-'));
  const edge=spawn('/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge',['--headless','--disable-gpu','--disable-background-networking','--disable-component-update','--disable-sync','--no-first-run','--no-default-browser-check','--remote-debugging-pipe',`--user-data-dir=${profile}`],{stdio:['ignore','pipe','pipe','pipe','pipe']});
  const pending=new Map();let sequence=0,buffer='';
  edge.stderr.on('data',data=>fs.appendFileSync(path.join(output,'edge.stderr'),data));
  edge.stdio[4].on('data',data=>{buffer+=data.toString();let end;while((end=buffer.indexOf('\0'))>=0){const message=JSON.parse(buffer.slice(0,end));buffer=buffer.slice(end+1);if(message.id){const task=pending.get(message.id);pending.delete(message.id);clearTimeout(task.timer);if(message.error)task.reject(new Error(`${task.method}: ${JSON.stringify(message.error)}`));else task.resolve(message.result);}}});
  edge.on('error',error=>{console.error('Start layout renderer failed',error,error.stack);for(const task of pending.values())task.reject(error);});
  function rpc(method,params={},sessionId){return new Promise((resolve,reject)=>{const id=++sequence;const timer=setTimeout(()=>{pending.delete(id);reject(new Error(`CDP timeout: ${method}`));},15000);pending.set(id,{method,resolve,reject,timer});edge.stdio[3].write(JSON.stringify({id,method,params,...(sessionId?{sessionId}:{})})+'\0');});}
  const reports=[];
  try {
    for(const page of ['system','carlife','diagnostics','carlife-offline'])for(const width of (page === 'carlife-offline' ? [390] : [360,390,1280])) {
      const {targetId}=await rpc('Target.createTarget',{url:'about:blank'});
      const {sessionId}=await rpc('Target.attachToTarget',{targetId,flatten:true});
      await rpc('Emulation.setDeviceMetricsOverride',{width,height:900,deviceScaleFactor:1,mobile:width<640,screenWidth:width,screenHeight:900},sessionId);
      await rpc('Page.enable',{},sessionId);
      await rpc('Page.navigate',{url:pathToFileURL(path.join(output,`${page}-fixture.html`)).href},sessionId);
      const {result}=await rpc('Runtime.evaluate',{expression:`new Promise(resolve=>setTimeout(()=>{const report=JSON.parse(document.getElementById('layout-report').textContent);resolve({...report,page:'${page}',width:${width},renderedState:document.getElementById('${page==='system'?'app-state':page.startsWith('carlife')?'phone-state':'collection-state'}').textContent});},800))`,awaitPromise:true,returnByValue:true},sessionId);
      if(page.startsWith('carlife')){
        const {result:channels}=await rpc('Runtime.evaluate',{expression:`({
          selected:document.querySelector('[data-path="siri_reply_channel"]').value,
          saved:document.getElementById('siri-saved').textContent,
          applied:document.getElementById('siri-applied').textContent,
          disabled:document.getElementById('config-fields').disabled
        })`,returnByValue:true},sessionId);
        result.value.siri=channels.value;
        if(page==='carlife') assert.deepEqual(channels.value,{selected:'ch4',saved:'CH5 → CH4 TTS 半双工',applied:'CH5 VR 半双工',disabled:false});
        else {assert.equal(channels.value.applied,'无法确认');assert.equal(channels.value.disabled,true);}
      }
      if(page==='carlife'){
        const {result:probe}=await rpc('Runtime.evaluate',{expression:`(async()=>{
          const byId=id=>document.getElementById(id);
          const fixtureFetch=window.fetch;
          let finish;
          window.fetch=(url,options)=>url==='/carlife/api/diag/ch4_ch5_duplex'
            ? new Promise(resolve=>{finish=resolve;}) : fixtureFetch(url,options);
          byId('release-vr').click();
          const stop=byId('cancel-probe');
          const running={stopHeight:stop.getBoundingClientRect().height,enabled:!stop.disabled,width:document.documentElement.scrollWidth};
          const completed=new Promise(resolve=>{
            const observer=new MutationObserver(()=>{observer.disconnect();resolve();});
            observer.observe(stop,{attributeFilter:['hidden']});
          });
          finish(new Response(JSON.stringify({
            mode:'release_vr',tone_hz:1000,tone_ms:3000,queued_packets:150,written_packets:150,peer_playback_confirmed:false,
            phases:[
              {phase:'before_vr_idle',observation_ms:751,ch5_packets:37,ch5_bytes:23680,ch5_rms_s16:1234.567,last_pcm_ms:735},
              {phase:'after_vr_idle',observation_ms:3002,ch5_packets:3,ch5_bytes:1920,ch5_rms_s16:0,last_pcm_ms:54}
            ]
          })));
          window.fetch=fixtureFetch;
          await completed;
          return {running,finished:stop.hidden&&byId('hardware-result').textContent.includes('54 ms'),width:document.documentElement.scrollWidth};
        })()`,awaitPromise:true,returnByValue:true},sessionId);
        result.value.probe=probe.value;
        assert.ok(probe.value.running.stopHeight>=44 && probe.value.running.enabled);
        assert.equal(probe.value.running.width,width);
        assert.equal(probe.value.finished,true);
        assert.equal(probe.value.width,width);
      }
      reports.push(result.value);
      assert.equal(result.value.viewport,width);assert.equal(result.value.horizontalOverflow,false);assert.equal(result.value.undersized.length,0);
      const screenshot=await rpc('Page.captureScreenshot',{format:'png',captureBeyondViewport:true},sessionId);
      fs.writeFileSync(path.join(output,`${page}-${width}.png`),Buffer.from(screenshot.data,'base64'));
      if(page==='carlife'&&width<=390){
        const {result:labels}=await rpc('Runtime.evaluate',{expression:`(()=>{
          document.querySelectorAll('details').forEach(d=>d.open=true);
          const ctx=document.createElement('canvas').getContext('2d');
          const clipped=[];
          for(const field of ['siri_reply_channel','telephony_mode']){
            const select=document.querySelector('[data-path="'+field+'"]');
            const css=getComputedStyle(select);
            ctx.font=css.fontSize+' '+css.fontFamily;
            const space=select.clientWidth-parseFloat(css.paddingLeft)-parseFloat(css.paddingRight)-24;
            for(const option of select.options){
              if(ctx.measureText(option.text).width>space) clipped.push(option.text);
            }
          }
          return clipped;
        })()`,returnByValue:true},sessionId);
        assert.deepEqual(labels.value,[], 'Audio options must fit the phone select');
        const {result:expanded}=await rpc('Runtime.evaluate',{expression:`(()=>{return {viewport:innerWidth,documentWidth:document.documentElement.scrollWidth,undersized:[...document.querySelectorAll('button,input,select')].filter(e=>e.getBoundingClientRect().width>0&&e.type!=='checkbox'&&e.getBoundingClientRect().height<44).map(e=>e.dataset.path||e.id)};})()`,returnByValue:true},sessionId);
        reports.push({page,width,expanded:true,...expanded.value});assert.equal(expanded.value.documentWidth,width);assert.equal(expanded.value.undersized.length,0);
        const full=await rpc('Page.captureScreenshot',{format:'png',captureBeyondViewport:true},sessionId);fs.writeFileSync(path.join(output,`carlife-${width}-expanded.png`),Buffer.from(full.data,'base64'));
      }
      await rpc('Target.closeTarget',{targetId});
    }
    fs.writeFileSync(path.join(output,'layout-report.json'),JSON.stringify(reports,null,2)+'\n');
    console.log(JSON.stringify(reports,null,2));
  } finally {
    edge.kill('SIGTERM');
    await new Promise(resolve=>edge.once('exit',resolve));
    fs.rmSync(profile,{recursive:true,force:true});
  }
}
main().catch(error=>{console.error('Offline layout validation failed',error,error.stack);process.exitCode=1;});
