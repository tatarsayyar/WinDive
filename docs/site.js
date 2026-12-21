'use strict';

const examples = [...document.querySelectorAll('.prompt [aria-live] span')];
const next = document.querySelector('.prompt button:not([data-orbit])');
let index = 0;
next.hidden = false;
next.addEventListener('click', () => {
  examples[index].hidden = true;
  index = (index + 1) % examples.length;
  examples[index].hidden = false;
});

const scenes = document.querySelectorAll('.scene');
const choices = document.querySelectorAll('.choices button');
function selectCase(selected) {
  choices.forEach((button,i) => {
    button.setAttribute('aria-expanded',String(i===selected));
    button.setAttribute('aria-disabled',String(i===selected));
    document.getElementById(button.getAttribute('aria-controls')).hidden = i!==selected;
    scenes[i].hidden = i!==selected;
  });
}
choices.forEach((button,i) => button.addEventListener('click',() => selectCase(i)));
selectCase(0);

document.querySelectorAll('.langs a').forEach(a => a.addEventListener('click', () => {
  try { localStorage.setItem('windive-language',a.hreflang); } catch {}
}));

// Deep links work from F1 in the Windows client, from GitHub, and without JavaScript.
const tour = document.getElementById('guide');
const cards = [...tour.querySelectorAll('article')];
const screens = [...tour.querySelectorAll('.shot')];
const back = tour.querySelector('[data-back]');
const forward = tour.querySelector('[data-next]');
const message = tour.querySelector('[role="status"]');
const links = [...tour.querySelectorAll('.guide-nav a')];
let page = 0;
function lesson(id) {
  return Math.max(0,cards.findIndex(card => card.id === id));
}
function showLesson(i) {
  page = i;
  const card = cards[page];
  cards.forEach(item => item.hidden = item !== card);
  const lit = card.dataset.lit.split(' ');
  screens.forEach(screen => {
    screen.hidden = screen.dataset.view !== card.dataset.screen;
    screen.querySelectorAll('button').forEach((button,j) => {
      button.classList.toggle('lit',lit.includes(String(j)));
    });
  });
  message.textContent = message.dataset.default;
  const group = links.filter(link => lesson(link.hash.slice(1)) <= i).pop();
  links.forEach(link => {
    if(link===group) link.setAttribute('aria-current','step');
    else link.removeAttribute('aria-current');
  });
  back.disabled = !page;
  forward.querySelector('span').textContent = page===cards.length-1 ? forward.dataset.end : forward.dataset.more;
  document.querySelectorAll('.langs a').forEach(link => {
    link.hash = location.hash.startsWith('#guide') ? card.id : '';
  });
}
function openStep(i,align=false) {
  history.replaceState(null,'','#'+cards[i].id);
  showLesson(i);
  if (align) tour.querySelector('.lesson').scrollIntoView({block:'start',behavior:'instant'});
}
function readHash() {
  const hash = location.hash.slice(1);
  showLesson(lesson(hash));
  if (hash==='release') {
    const notes=document.getElementById('release');
    if(notes) notes.open=true;
  }
  if(hash==='guide'||hash.startsWith('guide-')) {
    // The browser's default fragment scroll would skip the picture on mobile.
    requestAnimationFrame(() => tour.scrollIntoView({block:'start',behavior:'instant'}));
  }
}
tour.querySelectorAll('.device,.guide-nav,.tour-actions').forEach(el=>el.hidden=false);
tour.classList.add('ready');
back.addEventListener('click',()=>openStep(Math.max(0,page-1),true));
forward.addEventListener('click',()=>openStep((page+1)%cards.length,true));
links.forEach(link=>link.addEventListener('click',e=>{
  if(e.metaKey||e.ctrlKey||e.shiftKey||e.altKey)return;
  e.preventDefault();
  openStep(lesson(link.hash.slice(1)),true);
}));
tour.querySelectorAll('[data-place]').forEach(b=>b.addEventListener('click',()=>{
  const i = cards.findIndex(card=>card.id==='guide-'+b.dataset.place);
  if(i<0) {
    message.textContent=b.title;
  } else {
    openStep(i);
    if(b.parentElement.hidden) forward.focus({preventScroll:true});
    message.textContent=cards[i].querySelector('h3').textContent;
  }
}));
document.querySelector('.version[href="#release"]')?.addEventListener('click',()=> {
  const notes=document.getElementById('release');
  if (notes) notes.open=true;
});
window.addEventListener('hashchange',readHash);
readHash();

// Orbit is synthesized only on a user gesture. The two buttons share one voice.
function setupOrbit() {
  const controls = [...document.querySelectorAll('[data-orbit]')];
  const Context = window.AudioContext || window.webkitAudioContext;
  if (!Context || !controls.length) return;
  const ring = document.querySelector('.orb img');
  const core = document.querySelector('.core');
  const caption = document.querySelector('.prompt small');
  const original = caption.textContent;
  const ru = document.documentElement.lang === 'ru';
  const motion = matchMedia('(prefers-reduced-motion: reduce)');
  const length = 6.4;
  let audio, current;
  function state(on) {
    const play = ru ? 'Послушать «Орбиту»' : 'Play Orbit';
    const stop = ru ? 'Остановить «Орбиту»' : 'Stop Orbit';
    for (const button of controls) {
      button.disabled = false;
      button.title = on ? stop : play;
      button.setAttribute('aria-label',button.title);
    }
    core.closest('.visual').classList.toggle('sounding', on);
    caption.textContent = on ? (ru ? '♫ Орбита · Нажмите ещё раз, чтобы остановить' :
      '♫ Orbit · Press again to stop') : original;
  }

  function pulse(c) {
    if (motion.matches || !ring.animate) return;
    // Independent of the idle rotation. Scrub the glow with the actual mix,
    // including the delay tail and the volume ramp when stopped early.
    const timeline = (el, frames) => {
      const fx = el.animate(frames,{duration:1000,fill:'both'});
      fx.pause();
      return fx;
    };
    c.effects = [
      timeline(ring,[{scale:'1',filter:'brightness(1)'},{scale:'1.079',filter:'brightness(1.43)'}]),
      timeline(core,[{scale:'1'},{scale:'1.09'}])
    ];
    const samples = new Float32Array(c.meter.fftSize);
    let last = audio.currentTime, level = 0;
    function draw() {
      if (motion.matches) {
        c.effects.forEach(f => f.cancel());
        return;
      }
      c.meter.getFloatTimeDomainData(samples);
      let energy = 0;
      for (const v of samples) energy += v*v;
      const now = audio.currentTime;
      const target = Math.min(1, Math.sqrt(energy/samples.length)*23);
      const tau = target>level ? .033 : .135;
      level += (target-level)*(1-Math.exp(-(now-last)/tau));
      last = now;
      for (const fx of c.effects) fx.currentTime = Math.min(1000,level*1000);
      c.frame = requestAnimationFrame(draw);
    }
    draw();
  }

  function finish(c) {
    clearTimeout(c.timer);
    cancelAnimationFrame(c.frame);
    c.effects?.forEach(f=>f.cancel());
    c.out?.disconnect();
    c.echo?.disconnect();
    c.feedback?.disconnect();
    c.meter?.disconnect();
    if (current === c) {
      current = null;
      state(false);
      if (audio?.state==='running') audio.suspend().catch(()=>{});
    }
  }

  function stop() {
    const c = current;
    if (!c || c.stopping) return;
    if (!c.out) { finish(c); return; }
    c.stopping = true;
    clearTimeout(c.timer);
    const t = audio.currentTime;
    const gain = c.out.gain;
    const value = gain.value;
    if (gain.cancelAndHoldAtTime) gain.cancelAndHoldAtTime(t);
    else {
      gain.cancelScheduledValues(t);
      gain.setValueAtTime(value,t);
    }
    gain.linearRampToValueAtTime(0,t+.32);
    for (const source of c.sources) source.stop(t+.34);
    c.timer = setTimeout(()=>finish(c),460);
  }

  function score(c) {
    const t = audio.currentTime+.045;
    c.out = audio.createGain();
    c.meter = audio.createAnalyser();
    c.meter.fftSize = 1024;
    c.out.connect(c.meter).connect(audio.destination);
    const main = c.out.gain;
    main.setValueAtTime(0,t);
    main.linearRampToValueAtTime(.72,t+.12);
    main.setValueAtTime(.72,t+length-.95);
    main.linearRampToValueAtTime(0,t+length);
    c.echo = audio.createDelay();
    c.feedback = audio.createGain();
    c.echo.delayTime.value = .287;
    c.feedback.gain.value = .205;
    c.echo.connect(c.feedback);
    c.feedback.connect(c.echo);
    c.feedback.connect(c.out);
    function note(m,at,d,v,pad=false) {
      const start = t+at, f = 440*2**((m-69)/12);
      const env = audio.createGain(), pan = audio.createStereoPanner();
      pan.pan.value = .28*Math.sin(m*1.7);
      env.connect(pan);
      pan.connect(c.out);
      pan.connect(c.echo);
      env.gain.setValueAtTime(0,start);
      env.gain.linearRampToValueAtTime(v,start+(pad ? .22 : .011));
      if (pad) env.gain.setValueAtTime(.92*v,start+d*.60);
      env.gain.exponentialRampToValueAtTime(.00004,start+d);
      const partials = pad ? [[1,.87],[1.003,.42],[2,.16],[3,.042]] :
        [[1,1],[2.001,.26],[3.006,.095],[4.012,.07]];
      for (const [multiple,amp] of partials) {
        const o=audio.createOscillator(), g=audio.createGain();
        o.frequency.value=f*multiple;
        g.gain.value=amp;
        o.connect(g).connect(env);
        o.start(start);
        o.stop(Math.min(start+d+.02,t+length));
        c.sources.push(o);
      }
    }
    const chord=(ns,at,d,v)=>ns.forEach(n=>note(n,at,d,v,true));
    chord([38,45,57],0,3.4,.055);
    chord([34,41,53,60],2.2,2.7,.037);
    chord([38,45,57,64],4.12,2.1,.046);
    [[69,0],[76,.42],[81,1.05],[78,1.73],[74,2.36],[72,2.93],[69,3.4],[76,3.76],[74,4.23],[86,4.41]]
      .forEach(([m,at],k)=>note(m,at,2.2,k===9 ? .036 : .086));
    c.timer=setTimeout(()=>finish(c),length*1000+160);
    pulse(c);
  }
  async function toggle() {
    if (current) { stop(); return; }
    const c = current = {sources:[]};
    state(true);
    try {
      audio ??= new Context();
      await audio.resume();
      if (current===c) score(c);
      else if (!current) await audio.suspend();
    } catch {
      finish(c);
      caption.textContent = ru ? 'Не удалось включить звук' : 'Audio unavailable';
    }
  }
  state(false);
  controls.forEach(b=>b.addEventListener('click',toggle));
  document.addEventListener('keydown',e=>{if(e.key==='Escape')stop()});
  document.addEventListener('visibilitychange',()=>{if(document.hidden)stop()});
  window.addEventListener('pagehide',()=>{if(current)finish(current)});
}
setupOrbit();
