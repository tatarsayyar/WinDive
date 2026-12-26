// Orbit 15 · Squall — 100 s seamless stereo master.
// Three bands sampled at 25 Hz from the master.
(() => {
  'use strict';
  const Context=window.AudioContext || window.webkitAudioContext;
  const loop=100, envelope=atob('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');
  const silence=[0,0,0];
  function sample(seconds) {
    if(seconds==null)return silence;
    const f=seconds%loop*25, i=Math.floor(f), fraction=f-i;
    return [0,1,2].map(k=>{
      const j=i*3+k;
      return (envelope.charCodeAt(j)*(1-fraction)+envelope.charCodeAt((j+3)%envelope.length)*fraction)/255;
    });
  }
  const track=new URL('orbit-15-squall.mp3',document.currentScript.src);
  async function load(){
    const response=await fetch(track,{cache:'force-cache',priority:'high'});
    if(!response.ok)throw Error('Unable to load Orbit');
    return response.arrayBuffer();
  }
  // One tab, one document at a time. The URL fragment never reaches the server.
  // A finite playback position, timestamp, volume and playback intent are all we pass.
  const landing=location.hostname==='sayyar.space';
  const key=landing?'sayyar-orbit-level':'windive-orbit-volume';
  const stamp=()=>Date.now();
  function unpack(raw,limit){
    const m=/^o15-(\d{13})-(\d{1,6})-(\d{1,3})-([012])$/.exec(raw||'');
    if(!m||Math.abs(stamp()-Number(m[1]))>limit||+m[2]>=loop*1000||+m[3]<1||+m[3]>100)return null;
    return {date:+m[1],at:+m[2]/1000,level:+m[3]/100,mode:+m[4]};
  }
  const back=performance.getEntriesByType('navigation')[0]?.type==='back_forward';
  const initial=unpack(location.hash.slice(1),60000)||(back&&unpack(history.state?.squall,3600000));
  if(location.hash.startsWith('#o15-'))history.replaceState(history.state,'',location.pathname+location.search);
  if(back&&initial?.mode===2){
    initial.at=(initial.at+Math.max(0,stamp()-initial.date)*.001)%loop;
    initial.date=stamp();
  }
  let level=initial?.level||.36;
  if(!initial)try{
    const stored=Number(localStorage.getItem(key));
    if(stored>0&&stored<=1)level=stored;
  }catch{}
  const quiet=initial?.mode===0;
  let last='idle', callback;
  // On navigation let the short audio segment start before compiling graphics.
  // Never wait for a gesture, an unavailable decoder or a stalled connection.
  let ready;
  const incoming=initial?.mode===2?new Promise(resolve=>{
    ready=resolve;
    setTimeout(resolve,180);
  }):null;
  const notify=s=>{
    if(s==='playing'||s==='error')ready?.();
    if(last!==s){last=s;callback?.(s)}
  };
  // Start from a short range of the existing MP3, on exact MPEG frame boundaries.
  // No re-encoding. Fall back to the gapless master for other encodings or the seam.
  const encoderDelay=1105/48000, frameSec=1152/48000;
  async function prepare(ctx,raw,at){
    const full=async()=>{
      const pcm=await ctx.decodeAudioData(raw);
      if(Math.abs(pcm.duration-loop)>.1)throw Error('Unexpected audio duration');
      return {pcm,base:pcm.duration>loop+.025?encoderDelay:0};
    };
    const bytes=new Uint8Array(raw);
    const count=initial?.mode===2?112:320;
    if(at>loop-count*frameSec||bytes.length!==2208524||bytes[128]!==88)return full();
    // The Xing frame ends at 284 in Squall 269a5c17. Include bit reservoir preroll.
    const rate=[0,32,40,48,56,64,80,96,112,128,160,192,224,256,320];
    const first=Math.max(0,Math.floor(at/frameSec)-16);
    let pos=284,begin=pos;
    for(let i=0;i<first+count;i++){
      const header=bytes[pos+2],kbps=rate[header>>4];
      if(bytes[pos]!==255||bytes[pos+1]!==251||(header&12)!==4||!kbps)return full();
      if(i===first)begin=pos;
      pos+=3*kbps+((header>>1)&1);
    }
    let head;
    try{head=await ctx.decodeAudioData(raw.slice(begin,pos))}catch{return full()}
    if(Math.abs(head.duration-count*frameSec)>.0001)return full();
    const segment={pcm:head,base:encoderDelay-first*frameSec};
    segment.next=full().then(track=>{
      // If autoplay was blocked, first touch can go directly to the complete master.
      Object.assign(segment,track,{next:null});
      return track;
    },()=>null);
    return segment;
  }
  function create(){
    if(!Context&&typeof Audio!=='function')return null;
    let ctx,master,source,score,offset=initial?.at||0,start=0,desired=0,waiting=false,fade;
    let anchor=initial?.mode===2?initial.date:0;
    // On Android let the platform stream the MP3 immediately. Only one engine
    // owns playback. A browser denial leaves the transport ready for a real tap.
    const native=(!Context||/Android/i.test(navigator.userAgent))&&typeof Audio==='function';
    const media=native?new Audio():null;
    let requested=0;
    if(media){
      media.preload='auto';
      media.loop=true;
      media.playsInline=true;
      media.addEventListener('loadedmetadata',()=>{
        const elapsed=anchor?(stamp()-anchor)*.001:0;
        const at=(offset+(Math.max(0,elapsed)))%loop;
        if(at>0&&Number.isFinite(media.duration))media.currentTime=at;
        anchor=0;
      });
      media.addEventListener('playing',()=>{if(desired)notify('playing')});
      media.addEventListener('pause',()=>{if(desired&&media.paused)notify('blocked')});
      media.addEventListener('error',()=>{if(desired)notify('error')});
    }
    function ramp(v,d){
      const t=ctx.currentTime,g=master.gain;
      if(g.cancelAndHoldAtTime)g.cancelAndHoldAtTime(t);
      else {const now=g.value;g.cancelScheduledValues(t);g.setValueAtTime(now,t)}
      g.linearRampToValueAtTime(v,t+d);
    }
    function seconds(){
      if(media)return media.readyState?media.currentTime%loop:offset;
      if(!source)return anchor?(offset+Math.max(0,stamp()-anchor)*.001)%loop:offset;
      const out=ctx.getOutputTimestamp?.();
      const t=out?.performanceTime>0?Math.min(ctx.currentTime,out.contextTime+Math.max(0,performance.now()-out.performanceTime)/1000):ctx.currentTime;
      return (offset+Math.max(0,t-start))%loop;
    }
    function pack(){
      const mode=!desired?0:(last==='playing'||anchor)?2:1;
      return ['o15',stamp(),Math.floor(seconds()*1000),Math.round(level*100),mode].join('-');
    }
    function schedule(track,when,at){
      const node=ctx.createBufferSource();
      node.buffer=track.pcm;
      node.loop=!track.next;
      if(node.loop){
        node.loopStart=track.base;
        node.loopEnd=Math.min(track.pcm.duration,loop+track.base);
      }
      node.connect(master);
      node.start(when,track.base+at);
      return node;
    }
    function sync(){
      if(!desired)return;
      if(!source&&!waiting){
        waiting=true;
        notify(ctx.state==='running'?'loading':'blocked');
        score??=load().then(b=>prepare(ctx,b,offset));
        score.then(track=>{
          waiting=false;
          if(!desired)return;
          if(ctx.state!=='running'){notify('blocked');return}
          const elapsed=anchor?(stamp()-anchor)*.001:0;
          // Slow transfers must keep musical time even beyond the short decode window.
          if(elapsed>0){
            if(track.next&&elapsed+offset+track.base>track.pcm.duration-.75){
              waiting=true;
              track.next.then(full=>{waiting=false;if(full)sync();else{score=null;notify('error')}});
              return;
            }
            // Match the point that will be audible when the first new buffer reaches the device.
            const latency=Math.min(.25,(ctx.baseLatency||0)+(ctx.outputLatency||0));
            offset=(offset+elapsed+latency)%loop;
          }
          anchor=0;
          start=ctx.currentTime;
          source=schedule(track,start,offset);
          ramp(desired,initial?.mode===2 ? .008 : .14);
          if(track.next){
            const intro=source;
            track.next.then(masterTrack=>{
              if(source!==intro)return;
              if(!masterTrack){intro.stop();source=null;score=null;notify('error');return}
              // Both sources share one audio clock. Switch on the same sample.
              const when=ctx.currentTime+.12;
              const at=(offset+when-start)%loop;
              source=schedule(masterTrack,when,at);
              intro.stop(when);
            });
          }
          notify('playing');
        }).catch(()=>{score=null;waiting=false;notify('error')});
      }else if(ctx.state!=='running')notify('blocked');
      else if(source){ramp(desired,.085);notify('playing')}
      else notify('loading');
    }
    function play(v){
      clearTimeout(fade);
      level=v;
      desired=v*.72;
      if(media){
        media.volume=desired;
        if(!media.src)media.src=track.href;
        if(!media.paused&&last==='playing')return;
        const attempt=++requested;
        notify('loading');
        media.play().catch(err=>{
          if(attempt!==requested||!desired)return;
          notify(err.name==='NotAllowedError'?'blocked':'error');
        });
        return;
      }
      try{
        if(!ctx){
          ctx=new Context({latencyHint:'interactive'});
          master=ctx.createGain();
          master.gain.value=0;
          master.connect(ctx.destination);
          ctx.onstatechange=sync;
        }
        if(ctx.state!=='running')ctx.resume().then(sync,()=>notify('blocked'));
        sync();
      }catch{notify('error')}
    }
    function pause(){
      desired=0;
      if(media){requested++;media.pause();notify('idle');return}
      if(!ctx||!source||ctx.state!=='running'){
        if(ctx?.state==='running')ctx.suspend().catch(()=>{});
        notify('idle');return;
      }
      ramp(0,.31);notify('fading');
      clearTimeout(fade);
      fade=setTimeout(()=>{if(!desired){ctx.suspend().catch(()=>{});notify('idle')}},350);
    }
    function unlock(e){
      if(!e.isTrusted||!desired||(last!=='blocked'&&last!=='error')||e.ctrlKey||e.altKey||e.metaKey)return;
      if(e.type==='keydown'&&(e.repeat||e.key==='Escape'))return;
      if(e.target.closest?.('#motion,.sound-box,[data-orbit],.mix'))return;
      play(level);
    }
    for(const event of ['pointerdown','pointerup','touchend','keydown','click'])
      document.addEventListener(event,unlock,{capture:true,passive:true});
    function handoff(a){
      const url=new URL(a.href);
      if(url.hash||!['https://sayyar.space','https://windive.sayyar.space'].includes(url.origin)){
        location.assign(url.href);return;
      }
      const saved=pack();
      try{history.replaceState({...history.state,squall:saved},'')}catch{}
      url.hash=saved;
      location.assign(url.href);
    }
    addEventListener('pagehide',()=>{
      const saved=pack();
      try{history.replaceState({...history.state,squall:saved},'')}catch{}
      if(media){requested++;media.pause()}
      else if(ctx?.state==='running')ctx.suspend().catch(()=>{});
    });
    addEventListener('pageshow',e=>{
      if(!e.persisted||!desired)return;
      const saved=unpack(history.state?.squall,3600000);
      if(saved&&media&&media.readyState){
        media.currentTime=(saved.at+(saved.mode===2?Math.max(0,stamp()-saved.date)*.001:0))%loop;
      }
      if(saved&&source){
        source.stop();source.disconnect();source=null;
        offset=(saved.at+(saved.mode===2?Math.max(0,stamp()-saved.date)*.001:0))%loop;
      }
      play(level);
    });
    return {play,pause,handoff,bands:()=>sample(last==='playing'?seconds():null),
      get level(){return level},get quiet(){return !desired},
      listen(fn){callback=fn;fn(last)}};
  }
  // Begin loading and decoding before the UI and WebGL shaders initialize.
  const player=top===window?create():null;
  if(player&&!quiet)player.play(level);
  window.createOrbit=fn=>{player?.listen(fn);return player};
  // Only the effect buffer follows the frame budget. Keep text and controls native.
  window.createOrbit.incoming=incoming;
  window.createOrbit.resolution=()=>{
    const compact=matchMedia('(max-width: 760px), (max-height: 520px) and (pointer: coarse)');
    let tier=0,count=0,elapsed=0,previous=0;
    return {
      ratio(limit){
        const cap=compact.matches?[2.15,1.72,1.36,1.1][tier]:limit;
        return Math.min(devicePixelRatio,limit,cap);
      },
      adjust(now){
        if(!compact.matches||tier===3)return false;
        const dt=now-previous;
        previous=now;
        if(dt<=0||dt>240){count=elapsed=0;return false}
        elapsed+=dt;
        if(++count<18)return false;
        const slow=elapsed/count>20;
        count=elapsed=0;
        if(slow)tier++;
        return slow;
      }
    };
  };
})();
