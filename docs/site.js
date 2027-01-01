'use strict';

// The standalone page owns its player. The SAYYAR route borrows the existing one.
function mountWinDive(host) {
const lifetime=new AbortController();
const {signal}=lifetime;
// Opt-in only. Count actual animation draws, excluding background time.
const measuring = new URLSearchParams(location.search).get('fps')==='1';
const meter = measuring ? (()=>{
  const badge=document.createElement('output');
  badge.id='orbit-fps';
  badge.setAttribute('aria-hidden','true');
  document.body.append(badge);
  let start=0, frames=0, last=0;
  function reset(){start=frames=last=0;badge.textContent='— FPS'}
  reset();
  document.addEventListener('visibilitychange',reset,{signal});
  return {
    reset,
    draw(now){
      if(!start || now-last>1000){start=now;frames=0}
      else frames++;
      if(now-start>=1200){
        badge.textContent=Math.round(frames*1000/(now-start))+' FPS';
        start=now;frames=0;
      }
      last=now;
    }
  };
})() : null;
function measuredLink(path){
  if(!measuring)return path;
  const url=new URL(path,location.href);
  url.searchParams.set('fps','1');
  return url.href;
}

if(measuring)document.querySelectorAll('.langs a').forEach(a=>a.href=measuredLink(a.href));

// Localized pages and the embedded route get the version from the release feed.
const version = document.querySelector('.version');
if (version && /\b7\.0\.0\b/.test(version.textContent) && !version.querySelector('.edition')) {
  const edition = document.createElement('span');
  edition.className = 'edition';
  edition.textContent = 'Bubble 2.0';
  version.insertBefore(edition, version.querySelector('svg'));
}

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
window.addEventListener('hashchange',readHash,{signal});
readHash();

// A transparent layer of moving filaments. The original ring remains the
// fallback for disabled WebGL and lost graphics contexts.
function nebula(canvas) {
  const gl=canvas.getContext('webgl2',{alpha:true,antialias:false,depth:false,stencil:false});
  if(!gl)return null;
  const program=gl.createProgram();
  function shader(type,text) {
    const s=gl.createShader(type);
    gl.shaderSource(s,text);
    gl.compileShader(s);
    if(!gl.getShaderParameter(s,gl.COMPILE_STATUS))throw Error('Shader unavailable');
    gl.attachShader(program,s);
    gl.deleteShader(s);
  }
  shader(gl.VERTEX_SHADER,`#version 300 es
    uniform vec3 beat;
    out vec4 flow;
    void main(){
      float a=6.28318530718*float(gl_VertexID/2)/384.;
      float u=float(gl_VertexID%2)*2.-1.;
      float layer=float(gl_InstanceID);
      float t=beat.x,p=layer*1.618;
      float turn=a+.16*sin(2.*a+p+.27*t);
      float fold=sin(3.*turn+p+.32*t)+.48*cos(5.*a-1.6*p-.44*t);
      float swell=sin(2.*turn-1.6*p-.53*t);
      float depth=.5+.5*cos(3.*a-.63*t+2.*p);
      float radius=.647+.020*(layer-1.5)+.047*fold+.042*swell+.016*sin(4.*a+t*.52-p);
      radius+=(.055+.011*swell)*beat.y+.023*beat.z*sin(a*3.+p-t)+.009*sin(.92*t);
      float width=.051+.051*depth+.016*swell+.030*beat.y;
      radius+=u*width;
      gl_Position=vec4(radius*vec2(cos(a),sin(a)),0.,1.);
      flow=vec4(a,u,depth,p);
    }`);
  shader(gl.FRAGMENT_SHADER,`#version 300 es
    precision highp float;
    uniform vec3 beat;
    in vec4 flow;
    out vec4 color;
    void main(){
      float a=flow.x,u=flow.y,d=flow.z,p=flow.w,t=beat.x;
      float vein=u+.09*sin(a*4.+p-.52*t)+.064*cos(a*6.+t*.33+u*4.);
      float wave=.5+.5*cos(2.*a+t*.54+p+vein*.94);
      float core=1.-smoothstep(.03,1.,abs(u));
      float lace=vein*10.+.25*sin(vein*14.+a*5.-t);
      float filaments=pow(.5+.5*cos(lace*6.283185),4.)*(1.-smoothstep(.18,.58,fwidth(lace)));
      float edge=exp(-abs(vein-.38)*29.);
      float spec=pow(.5+.5*cos(3.*a-1.05*t+p+.84*vein),8.);
      float energy=(.39+.52*wave+.32*spec)*(.66+.34*d);
      float lum=core*energy*(.16+.34*filaments+.88*edge)*(.76+.46*beat.y+.68*beat.z);
      vec3 warm=mix(vec3(.92,.008,.035),vec3(1.,.36,.16),spec*.71+edge*.26);
      color=vec4(lum*warm,lum);
    }`);
  gl.linkProgram(program);
  if(!gl.getProgramParameter(program,gl.LINK_STATUS))throw Error('Program unavailable');
  gl.useProgram(program);
  const beat=gl.getUniformLocation(program,'beat');
  gl.enable(gl.BLEND);
  gl.blendFunc(gl.ONE,gl.ONE);
  const resolution=window.createOrbit?.resolution?.();
  let size=0;
  const fit=()=>{
    size=Math.min(1620,Math.ceil(canvas.clientWidth*(resolution?.ratio(2)??Math.min(2,devicePixelRatio))));
  };
  fit();
  const sizes=new ResizeObserver(fit);
  sizes.observe(canvas);
  signal.addEventListener('abort',()=>sizes.disconnect(),{once:true});
  return (t,low,high,now)=>{
    if(resolution?.adjust(now))fit();
    if(!size||gl.isContextLost())return;
    if(canvas.width!==size||canvas.height!==size){
      canvas.width=canvas.height=size;
      gl.viewport(0,0,size,size);
    }
    gl.clear(gl.COLOR_BUFFER_BIT);
    gl.uniform3f(beat,t,low,high);
    gl.drawArraysInstanced(gl.TRIANGLE_STRIP,0,770,4);
  };
}

function setupOrbit() {
  const buttons = [...document.querySelectorAll('[data-orbit]')];
  if(!buttons.length)return;
  const ru=document.documentElement.lang==='ru';
  const ring=document.querySelector('.orb');
  const visual=document.querySelector('.visual');
  const caption=document.querySelector('.prompt small');
  const original=caption.textContent;
  const motion=matchMedia('(prefers-reduced-motion: reduce)');
  const bars=buttons.map(b=>[...b.querySelectorAll('line')]);
  const base=bars[0].map(line=>Number(line.dataset.h));
  const levelKey='windive-orbit-volume';
  let volume=.36, active=false, frame=0, visible=true, paint, time=0;
  let levels=[0,0,0], bass=0, middle=0, air=0;
  const volumeLabel=ru?'Громкость «Орбиты»':'Orbit volume';
  const strip=document.createElement('label');
  strip.className='mix';
  strip.innerHTML='<span>♫ '+(ru?'Орбита 15 · Шквал':'Orbit 15 · Squall')+'</span><input type="range" min="1" max="100">';
  const slider=strip.querySelector('input');
  slider.setAttribute('aria-label',volumeLabel);
  strip.hidden=true;
  caption.after(strip);
  function gain(n) {
    volume=Math.min(1,Math.max(.01,n));
    slider.value=Math.round(volume*100);
    try{localStorage.setItem(levelKey,String(volume))}catch{}
  }
  try { volume=Number(localStorage.getItem(levelKey))||volume; } catch {}
  gain(volume);
  function change(state) {
    active=state==='playing'||state==='loading';
    if(!active)levels=[0,0,0];
    for (const button of buttons) {
      button.disabled=false;
      button.title=active?(ru?'Остановить «Орбиту»':'Stop Orbit'):(ru?'Послушать «Орбиту»':'Play Orbit');
      button.title+=ru?' · Шквал':' · Squall';
      button.setAttribute('aria-label',button.title);
    }
    visual.classList.toggle('sounding',active);
    strip.hidden=!active;
    caption.hidden=active;
    caption.textContent=state==='error'?(ru?'Не удалось включить звук':'Audio unavailable'):original;
  }
  const player=host?host.listen(change):window.createOrbit?.(change);
  if(!player)buttons.forEach(b=>b.disabled=true);
  const link=document.querySelector('.maker');
  link.href=measuredLink((host?'/':'https://sayyar.space/')+(ru?'ru/':'en/'));
  if(player){
    gain(player.level);
    if(!host)for(const a of [link,...document.querySelectorAll('.langs a')]){
      a.addEventListener('click',e=>{
        if(e.defaultPrevented||e.button||e.ctrlKey||e.metaKey||e.altKey||e.shiftKey||a.hash)return;
        e.preventDefault();
        player.handoff(a);
      });
    }
    function toggle() {
      if(active)player.pause();
      else player.play(volume);
    }
    slider.oninput=()=>{
      gain(Number(slider.value)/100);
      if(active)player.play(volume);
    };
    buttons.forEach(b=>b.addEventListener('click',toggle));
    document.addEventListener('keydown',e=>{if(e.key==='Escape' && active)toggle()},{signal});
  }

  const canvas=document.createElement('canvas');
  canvas.setAttribute('aria-hidden','true');
  ring.querySelector('img').after(canvas);
  function init(){
    try { paint=nebula(canvas); } catch { paint=null; }
    ring.classList.toggle('layers',!!paint);
  }
  canvas.addEventListener('webglcontextlost',e=>{
    e.preventDefault();
    ring.classList.remove('layers');
    paint=null;
  });
  canvas.addEventListener('webglcontextrestored',init,{signal});
  let waiting=!!window.createOrbit?.incoming;
  let last=0, moving=false;
  const image=ring.querySelector('img');
  const glow=ring.querySelector('.core');
  function draw(t) {
    const dt=Math.min(65,t-last);
    if(dt>=(motion.matches?30:14)) {
      last=t;
      meter?.draw(t);
      time+=dt*.001;
      if(active)levels=player.bands();
      const smooth=(a,b,attack,release)=>a+(b-a)*(1-Math.exp(-dt/(b>a?attack:release)));
      // Accentuate the strong Squall attacks while keeping quiet passages soft.
      const low=levels[0];
      bass=motion.matches?smooth(bass,low,22,96):smooth(bass,low*(1.05+.30*low),26,102);
      middle=smooth(middle,levels[1],39,120);
      air=smooth(air,levels[2],18,86);
      const breath=.5-.5*Math.cos(time*(motion.matches ? .98:1.15));
      const drive=.8*bass+.2*middle;
      const shine=.35*middle+.65*air;
      // Both controls share the same three bands sampled on the playback clock.
      // Reduce travel on motion-sensitive desktops, retaining the beat and glow.
      const calm=motion.matches;
      const pulse=Math.min(1.2,.48*bass+.38*middle+.30*air);
      // Let the outer glow trail the bass without resizing the control itself.
      const swell=calm?0:.06*breath+.13*drive;
      glow.style.setProperty('--pulse',(1+swell).toFixed(3));
      if(paint)paint(calm?0:time*1.12,calm?0:drive,shine,t);
      image.style.scale=calm?"1":(1+.052*(breath-.5)+.085*pulse).toFixed(4);
      image.style.opacity=Math.min(1,(paint?.62:.69)+.13*breath+.18*shine+.21*pulse).toFixed(3);
      glow.style.setProperty('--halo',Math.min(1,.17+.27*breath+.82*pulse).toFixed(3));
      if(active||middle>.008||bass>.008||air>.008||moving){
        moving=active||middle>.008||bass>.008||air>.008;
        const [lo,mid,hi]=[bass,middle,air];
        const peaks=[hi,.73*mid+.27*hi,lo,.56*lo+.44*mid,mid,.75*hi+.25*mid];
        for(let i=0;i<base.length;i++){
          const h=moving?Math.min(10,.75+.17*base[i]+10.7*peaks[i]):base[i];
          const top=(12-h).toFixed(2),bottom=(12+h).toFixed(2);
          for(const group of bars){
            group[i].setAttribute('y1',top);
            group[i].setAttribute('y2',bottom);
          }
        }
      }
    }
    frame=requestAnimationFrame(draw);
  }
  function refresh() {
    if(signal.aborted)return;
    cancelAnimationFrame(frame);
    const run=visible&&!document.hidden;
    ring.classList.toggle('resting',!run);
    if(!run){meter?.reset();return}
    if(!waiting&&paint===undefined)init();
    last=performance.now();
    frame=requestAnimationFrame(draw);
  }
  if(waiting)window.createOrbit.incoming.then(()=>{waiting=false;refresh()});
  motion.addEventListener('change',refresh,{signal});
  document.addEventListener('visibilitychange',refresh,{signal});
  const observer=new IntersectionObserver(([item])=>{
    visible=item.isIntersecting;
    refresh();
  });
  observer.observe(visual);
  signal.addEventListener('abort',()=>{
    observer.disconnect();
    cancelAnimationFrame(frame);
    if(paint)canvas.getContext('webgl2')?.getExtension('WEBGL_lose_context')?.loseContext();
  },{once:true});
  refresh();
}
setupOrbit();
return ()=>lifetime.abort();
}
if(document.currentScript)mountWinDive();
