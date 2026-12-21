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
    return {play,pause};
  }
  // Warm only the sample buffer. This does not create or resume a live audio context.
  create.preload=()=>{
    if (!score && window.Worker && window.AudioBuffer && !navigator.connection?.saveData)
      score=prepare().catch(()=>{score=null;return null});
  };
  window.createOrbit=create;
})();
