// Orbit · a 64-second miniature in D minor. No files, requests or microphone.
(() => {
  'use strict';
  const rate = 24000, frames = rate * 64;
  function render() {
    const leftChannel=new Float32Array(frames), rightChannel=new Float32Array(frames);
    const pad = [[1,.87],[1.003,.42],[2,.16],[3,.042]];
    const bell = [[1,1],[2.001,.26],[3.006,.095],[4.012,.07]];
    // Each sinusoid is evaluated by recurrence. Mix releases modulo the exact
    // loop length, so the first samples include the previous phrase's tail.
    function note(m, start, duration, volume, sustained=false) {
      const first=Math.round(start*rate), length=Math.round(duration*rate);
      const pan=(1+.28*Math.sin(m*1.7))*Math.PI/4;
      const l=Math.cos(pan), r=Math.sin(pan);
      const attack=Math.round(rate*(sustained ? .22 : .011));
      const release=sustained ? Math.round(length*.60) : attack;
      const end=length-Math.round(rate*.025);
      const sustain=sustained ? .92 : 1;
      const decay=Math.pow(.00004/(sustain*volume),1/(end-release));
      const base=2*Math.PI*440*2**((m-69)/12)/rate;
      for(const [ratio,amp] of sustained ? pad : bell) {
        const step=base*ratio, coeff=2*Math.cos(step);
        let prev=-Math.sin(step), wave=0, level=0, dst=first;
        for(let j=0;j<length;j++) {
          if(j<=attack) level=volume*j/attack;
          else if(j<=release) level=volume*(1-.08*(j-attack)/(release-attack));
          else if(j<end) level*=decay;
          else level=.00004*(length-j)/(length-end);
          const value=wave*amp*level;
          leftChannel[dst]+=l*value;
          rightChannel[dst]+=r*value;
          if(++dst===frames)dst=0;
          const next=coeff*wave-prev;
          prev=wave;
          wave=next;
        }
      }
    }
    const chord = (pitches,t,d,v) => pitches.forEach(m=>note(m,t,d,v,true));
    chord([38,45,57],0,3.4,.055);
    chord([34,41,53,60],2.2,2.7,.037);
    chord([38,45,57,64],4.12,3.55,.046);
    [[69,0],[76,.42],[81,1.05],[78,1.73],[74,2.36],[72,2.93],[69,3.4],[76,3.76],[74,4.23],[86,4.41]]
      .forEach(([m,t],k)=>note(m,t,2.2,k===9 ? .036 : .086));
    // Bass, open voicing, then the two answering halves of each phrase.
    const bars = [
      [[34,41,53,60], [36,43,52,62], [65,69,72,76,74], [67,72,79,76,74]],
      [[41,48,57,64], [33,40,55,62], [69,72,77,81,79], [76,74,69,64]],
      [[38,45,53,60], [31,38,53,58], [65,69,76,74],    [62,65,70,74,69]],
      [[34,41,57,62], [36,43,55,64], [70,77,81,84,81], [79,76,72,74]],
      [[29,36,52,57], [33,40,55,62], [69,76,77,84,81], [76,79,74,69]],
      [[38,45,53,64], [34,41,57,60], [69,76,81,77,74], [72,69,77,81,86]],
      [[31,38,53,58], [36,43,52,62], [79,77,74,70],    [67,72,76,74]],
      [[41,48,57,64], [34,41,53,60], [69,72,76,77,72], [65,69,74,72]],
      [[31,38,53,58], [33,40,55,62], [62,69,70,65],    [64,67,74,76]]
    ];
    bars.forEach(([a,b,left,right],i)=>{
      const t=(i+1)*6.4;
      const energy=[.88,.94,.72,.96,1,.95,.78,.76,.71][i];
      for (const [offset,voicing,notes] of [[0,a,left],[3.2,b,right]]) {
        chord(voicing,t+offset,4.45,.039*energy);
        const rhythm=notes.length===5 ? [0,.42,1.05,1.73,2.36] : [0,.64,1.46,2.28];
        notes.forEach((m,j)=>note(m,t+offset+rhythm[j],2.55,energy*(j===0 ? .078 : .066)));
        if (i>=3 && i<=6) {
          note(voicing[1]+12,t+offset+.82,1.9,.025);
          note(voicing[2]+12,t+offset+2.76,1.9,.023);
        }
      }
    });
    // Pick-up across the downbeat: keep the suspended A ringing under the opening D.
    chord([45,52,57],62.95,2.65,.022);
    note(64,63.52,1.91,.042);
    return [leftChannel,rightChannel];
  }

  if (typeof window==='undefined') {
    const channels=render();
    self.postMessage(channels,channels.map(c=>c.buffer));
    return;
  }
  const url=document.currentScript?.src;
  const Context=window.AudioContext || window.webkitAudioContext;
  let score;
  function prepare(ctx) {
    // Render once off the animation thread, transfer PCM, then release the worker.
    return new Promise(resolve=>{
      if (url && window.Worker) {
        try {
          const worker=new Worker(url);
          worker.onmessage=e=>{worker.terminate();resolve(e.data)};
          worker.onerror=()=>{worker.terminate();resolve(render())};
          return;
        } catch { /* Local rendering is also available under restrictive policies. */ }
      }
      resolve(render());
    }).then(channels=>{
      const pcm=ctx ? ctx.createBuffer(2,frames,rate) : new AudioBuffer({numberOfChannels:2,length:frames,sampleRate:rate});
      channels.forEach((channel,i)=>pcm.copyToChannel(channel,i));
      return pcm;
    });
  }

  function create(onState) {
    if (!Context) return null;
    let ctx, master, meter, source, pauseTimer, desired=0, last='idle', ready=false;
    function notify(state) {
      if(last===state)return;
      last=state;
      onState(state, meter);
    }
    function ramp(value, duration) {
      const now=ctx.currentTime, gain=master.gain;
      const previous=gain.value;
      if (gain.cancelAndHoldAtTime) gain.cancelAndHoldAtTime(now);
      else {
        gain.cancelScheduledValues(now);
        gain.setValueAtTime(previous,now);
      }
      gain.linearRampToValueAtTime(value,now+duration);
    }
    function sync() {
      if (!desired) {
        if (ctx.state==='running' && last!=='fading') ctx.suspend().catch(()=>{});
        return;
      }
      if (ctx.state!=='running') { notify('blocked'); return; }
      if (source) {
        ramp(desired,.18);
        notify('playing');
        return;
      }
      if (ready) return;
      ready=true;
      notify('loading');
      score ??= prepare(ctx);
      score.then(pcm=>{
        ready=false;
        if (!desired || ctx.state!=='running') return;
        if (!pcm) { sync();return; }
        source=ctx.createBufferSource();
        source.buffer=pcm;
        source.loop=true;
        source.loopEnd=64;
        const echo=ctx.createDelay(), feedback=ctx.createGain();
        echo.delayTime.value=.287;
        feedback.gain.value=.205;
        echo.connect(feedback);
        feedback.connect(echo);
        feedback.connect(master);
        source.connect(master);
        source.connect(echo);
        source.start();
        ramp(desired,.28);
        notify('playing');
      }).catch(()=>{score=null;ready=false;notify('error')});
    }
    function play(volume) {
      clearTimeout(pauseTimer);
      desired=volume;
      try {
        if (!ctx) {
          ctx=new Context();
          master=ctx.createGain();
          master.gain.value=0;
          meter=ctx.createAnalyser();
          meter.fftSize=1024;
          master.connect(meter).connect(ctx.destination);
          ctx.onstatechange=sync;
        }
        if (ctx.state!=='running') ctx.resume().then(sync,()=>notify('blocked'));
        sync();
      } catch { notify('error') }
    }
    function pause() {
      desired=0;
      if (!ctx || ctx.state!=='running' || !source) {
        if (ctx?.state==='running') ctx.suspend().catch(()=>{});
        notify('idle');
        return;
      }
      ramp(0,.34);
      notify('fading');
      clearTimeout(pauseTimer);
      pauseTimer=setTimeout(()=>{
        if(desired)return;
        ctx.suspend().catch(()=>{});
        notify('idle');
      },390);
    }
    // Retry a blocked autoplay synchronously inside a real user gesture.
    // Exclude the transport buttons: their own click must toggle exactly once.
    function unlock(e){
      if(!e.isTrusted||!desired||last!=='blocked'||e.ctrlKey||e.altKey||e.metaKey)return;
      if(e.type==='keydown'&&(e.repeat||e.key==='Escape'))return;
      if(e.target.closest?.('#motion,.sound-box,[data-orbit],.mix'))return;
      play(desired);
    }
    for(const event of ['pointerdown','pointerup','touchend','keydown','click'])
      document.addEventListener(event,unlock,{capture:true,passive:true});
    return {play,pause,get pending(){return desired>0&&last==='blocked'}};
  }
  // Warm only the sample buffer. This does not create or resume a live audio context.
  create.preload=()=>{
    if (!score && window.Worker && window.AudioBuffer && !navigator.connection?.saveData)
      score=prepare().catch(()=>{score=null;return null});
  };
  // One audio clock in the tab that started the music. The other tab receives
  // transport state and three normalized levels, never PCM or page content.
  const hub='https://sayyar.space', product='https://windive.sayyar.space';
  const valid=id=>typeof id==='string' && /^[a-f0-9]{32}$/.test(id);
  function openChannel(id,receive) {
    const bus=new BroadcastChannel('orbit.'+id);
    bus.onmessage=e=>receive(e.data);
    return {send:data=>bus.postMessage(data),close:()=>bus.close()};
  }
  // BroadcastChannel is origin-scoped. Only the hub embeds this silent adapter.
  if(location.pathname==='/orbit-link.html' && location.origin===product && parent!==window) {
    const id=location.hash.slice(1);
    if(!valid(id))return;
    const post=packet=>parent.postMessage({id,packet},hub);
    const bus=openChannel(id,post);
    addEventListener('message',e=>{
      if(e.origin===hub && e.source===parent && e.data?.id===id)bus.send(e.data.packet);
    });
    post({type:'attached'});
    return;
  }
  function transport(id,receive) {
    if(location.origin===product)return openChannel(id,receive);
    const port=document.createElement('iframe');
    port.hidden=true;
    port.title='Orbit';
    let attached=false;
    function message(e){
      if(e.origin!==product||e.source!==port.contentWindow||e.data?.id!==id)return;
      const data=e.data.packet;
      if(data?.type==='attached')attached=true;
      receive(data);
    }
    addEventListener('message',message);
    port.src=product+'/orbit-link.html#'+id;
    document.body.append(port);
    return {
      send(packet){if(attached)port.contentWindow?.postMessage({id,packet},product)},
      close(){removeEventListener('message',message);port.remove()}
    };
  }
  create.pair=function({link,playing,level,set,display,readMeter,onMeter,local,pending}) {
    const apex=location.origin===hub;
    const enabled=(apex||location.origin===product)&&top===window&&window.BroadcastChannel&&crypto.randomUUID;
    // A deliberate pause follows only the next normal link, not future visits.
    const quiet=location.hash.match(/^#orbit-quiet-([1-9]\d?|100)$/);
    if(quiet)history.replaceState(history.state,'',location.pathname+location.search);
    const incoming=location.hash.startsWith('#orbit-')?location.hash.slice(7):history.state?.orbit;
    let guest=!!enabled&&valid(incoming);
    let bus,id,pulse,watch,deadline=0,connected=false,visible=false,last=null;
    const validLevel=v=>Number.isFinite(v)&&v>0&&v<=1;
    const send=packet=>bus?.send(packet);
    function disconnect(keepHistory=false){
      clearInterval(pulse);
      clearInterval(watch);
      bus?.close();
      bus=null;
      if(guest&&!keepHistory&&history.state?.orbit===id)history.replaceState(null,'');
      guest=connected=false;
    }
    function state(){
      if(!guest && connected)send({type:'state',on:playing(),level:level()});
    }
    function hello(){
      send({type:'hello',visible:!document.hidden});
    }
    function receive(data){
      if(!data)return;
      if(guest){
        if(data.type==='attached')hello();
        if(data.type==='end'){
          disconnect();
          local(last);
        } else if(data.type==='state' && typeof data.on==='boolean' && validLevel(data.level)){
          connected=true;
          deadline=Date.now()+12000;
          if(!last||data.on!==last.on||last.level!==data.level)display(data.on,data.level);
          last=data;
        } else if(data.type==='meter' && onMeter && Array.isArray(data.bands) &&
          data.bands.length===3 && data.bands.every(n=>Number.isFinite(n)&&n>=0&&n<=1)){
          onMeter(data.bands);
        }
        return;
      }
      if(data.type==='hello'){
        connected=true;
        visible=data.visible===true;
        deadline=Date.now()+12000;
        state();
      } else if(data.type==='control'&&typeof data.on==='boolean'&&validLevel(data.level)){
        set(data.on,data.level);
        state();
      } else if(data.type==='leave'){
        visible=false;
        connected=false;
        deadline=Date.now()+10000;
      }
    }
    function join(key){
      id=key;
      bus=transport(id,receive);
      deadline=Date.now()+(guest?5000:30000);
      watch=setInterval(()=>{
        if(Date.now()>deadline){
          if(connected&&document.hidden)return;
          const remote=guest;
          disconnect();
          if(remote)local(last);
        } else if(guest)hello();
      },1500);
      if(guest)hello();
      else if(readMeter)pulse=setInterval(()=>{
        if(connected&&visible&&playing())send({type:'meter',bands:readMeter()});
      },40);
    }
    if(guest){
      history.replaceState({orbit:incoming},'',location.pathname+location.search);
      join(incoming);
    }
    function ordinary(e){return !e.button&&!e.ctrlKey&&!e.altKey&&!e.metaKey&&!e.shiftKey&&!e.defaultPrevented}
    link.addEventListener('click',e=>{
      if(!enabled||!ordinary(e))return;
      if(guest){
        if(!connected)return;
        e.preventDefault();
        send({type:'leave'});
        window.close();
        setTimeout(()=>location.replace(link.href),250);
      } else if(playing()||pending()){
        e.preventDefault();
        disconnect();
        join(crypto.randomUUID().replaceAll('-',''));
        const url=new URL(link.href);
        url.hash='orbit-'+id;
        window.open(url.href,'_blank','noopener');
      } else {
        e.preventDefault();
        const url=new URL(link.href);
        url.hash='orbit-quiet-'+Math.round(level()*100);
        location.assign(url.href);
      }
    });
    if(!apex)document.querySelectorAll('.langs a').forEach(a=>a.addEventListener('click',e=>{
      if(!guest||!ordinary(e))return;
      e.preventDefault();
      const url=new URL(a.href);
      url.hash='orbit-'+id;
      location.replace(url.href);
    }));
    addEventListener('pagehide',()=>{
      send({type:guest?'leave':'end'});
      disconnect(true); // Keep the session on reload and in the back/forward cache.
    });
    addEventListener('pageshow',e=>{
      if(e.persisted&&valid(history.state?.orbit)&&!bus){
        guest=true;
        last=null;
        join(history.state.orbit);
      }
    });
    document.addEventListener('visibilitychange',()=>{if(guest){deadline=Date.now()+12000;hello()}});
    return {
      quiet:quiet?Number(quiet[1])/100:0,
      get guest(){return guest},
      get sharing(){return !!bus},
      state,
      control(on,value){send({type:'control',on,level:value})}
    };
  };
  window.createOrbit=create;
})();
