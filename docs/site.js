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

// A transparent layer of moving filaments. The original ring remains the
// fallback for reduced motion, disabled WebGL and lost graphics contexts.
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
      radius+=.023*beat.y+.012*beat.z*sin(a*3.+p-t)+.009*sin(.92*t);
      float width=.051+.051*depth+.016*swell+.013*beat.y;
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
      float lum=core*energy*(.16+.34*filaments+.88*edge)*(.76+.26*beat.y+.48*beat.z);
      vec3 warm=mix(vec3(.92,.008,.035),vec3(1.,.36,.16),spec*.71+edge*.26);
      color=vec4(lum*warm,lum);
    }`);
  gl.linkProgram(program);
  if(!gl.getProgramParameter(program,gl.LINK_STATUS))throw Error('Program unavailable');
  gl.useProgram(program);
  const beat=gl.getUniformLocation(program,'beat');
  gl.enable(gl.BLEND);
  gl.blendFunc(gl.ONE,gl.ONE);
  let size=0;
  const fit=()=>{
    size=Math.min(1620,Math.ceil(canvas.clientWidth*Math.min(2,devicePixelRatio)));
  };
  fit();
  new ResizeObserver(fit).observe(canvas);
  return (t,low,high)=>{
    if(!size||gl.isContextLost())return;
    if(canvas.width!==size){
      canvas.width=canvas.height=size;
      gl.viewport(0,0,size,size);
    }
    gl.clear(gl.COLOR_BUFFER_BIT);
    gl.uniform3f(beat,t,low,high);
    gl.drawArraysInstanced(gl.TRIANGLE_STRIP,0,770,4);
  };
}

// Three coarse levels, normalized for the user's volume. No audio data
// leaves the document that owns the player.
function spectrum(meter,volume,bins) {
  meter.getByteFrequencyData(bins);
  const hz=meter.context.sampleRate/meter.fftSize;
  function band(lo,hi) {
    let peak=0;
    for(let i=Math.max(1,Math.round(lo/hz));i<=Math.round(hi/hz);i++)peak=Math.max(peak,bins[i]);
    return Math.max(0,Math.min(1,(peak-106-59*Math.log10(Math.max(.06,volume)))/111));
  }
  return [band(50,250),band(260,890),band(900,3200)];
}

function setupOrbit() {
  const buttons = [...document.querySelectorAll('[data-orbit]')];
  if(!buttons.length)return;
  const host='https://sayyar.space';
  const linked=parent!==window && new URLSearchParams(location.search).get('orbit')==='1';
  const ru=document.documentElement.lang==='ru';
  const ring=document.querySelector('.orb');
  const visual=document.querySelector('.visual');
  const caption=document.querySelector('.prompt small');
  const original=caption.textContent;
  const motion=matchMedia('(prefers-reduced-motion: reduce)');
  const bars=buttons.map(b=>[...b.querySelectorAll('line')]);
  const bins=new Uint8Array(512);
  const levelKey='windive-orbit-volume';
  let volume=1, meter, active=false, frame=0, visible=true, paint, time=0;
  let levels=[0,0,0], bass=0, middle=0, air=0;
  const volumeLabel=ru?'Громкость «Орбиты»':'Orbit volume';
  const strip=document.createElement('label');
  strip.className='mix';
  strip.innerHTML='<span>♫ '+(ru?'Орбита':'Orbit')+'</span><input type="range" min="1" max="100">';
  const slider=strip.querySelector('input');
  slider.setAttribute('aria-label',volumeLabel);
  strip.hidden=true;
  caption.after(strip);
  function gain(n) {
    volume=Math.min(1,Math.max(.01,n));
    slider.value=Math.round(volume*100);
    try{localStorage.setItem(levelKey,String(volume))}catch{}
  }
  try { volume=Number(localStorage.getItem(levelKey))||1; } catch {}
  gain(volume);
  function send(type,fields={}) {
    if(linked)parent.postMessage({orbit:type,...fields},host);
  }
  function change(state, analyser) {
    meter=analyser;
    if(meter){meter.maxDecibels=-14;meter.smoothingTimeConstant=.47}
    active=state==='playing'||state==='loading';
    if(!active)levels=[0,0,0];
    for (const button of buttons) {
      button.disabled=false;
      button.title=active?(ru?'Остановить «Орбиту»':'Stop Orbit'):(ru?'Послушать «Орбиту»':'Play Orbit');
      button.setAttribute('aria-label',button.title);
    }
    visual.classList.toggle('sounding',active);
    strip.hidden=!active;
    caption.hidden=active;
    caption.textContent=state==='error'?(ru?'Не удалось включить звук':'Audio unavailable'):original;
  }
  const player=linked?null:window.createOrbit?.(change);
  if(linked) {
    window.addEventListener('message',e=>{
      if(e.origin!==host||e.source!==parent)return;
      const data=e.data;
      if(data?.orbit==='state' && typeof data.playing==='boolean' && Number.isFinite(data.volume)) {
        if(data.volume>0)gain(data.volume);
        change(data.playing?'playing':'idle');
      }
      if(data?.orbit==='meter' && active && Array.isArray(data.values) && data.values.length===3 &&
         data.values.every(x=>Number.isFinite(x)&&x>=0&&x<=1))levels=data.values;
    });
    document.addEventListener('click',e=>{
      const a=e.target.closest('a');
      if(!a||e.ctrlKey||e.shiftKey||e.altKey||e.metaKey||e.defaultPrevented)return;
      if(a.matches('.maker')){e.preventDefault();send('home')}
      else if(a.matches('.langs a')){
        e.preventDefault();
        const next=new URL(a.href);
        next.searchParams.set('orbit','1');
        location.replace(next.href);
      } else if(a.origin!==location.origin) {
        a.target='_blank';
        a.rel='noopener noreferrer';
      }
    });
    send('ready',{lang:ru?'ru':'en'});
  } else if(player) {
    change('idle');
    if('requestIdleCallback' in window)requestIdleCallback(window.createOrbit.preload,{timeout:1500});
    window.addEventListener('pagehide',()=>{if(active)player.pause()});
  }
  function toggle() {
    if(linked)send('toggle');
    else if(active)player.pause();
    else player.play(.72*volume);
  }
  slider.oninput=()=>{
    gain(Number(slider.value)/100);
    if(linked)send('volume',{value:volume});
    else if(active)player.play(.72*volume);
  };
  buttons.forEach(b=>b.addEventListener('click',toggle));
  document.addEventListener('keydown',e=>{if(e.key==='Escape' && active)toggle()});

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
  canvas.addEventListener('webglcontextrestored',init);
  let last=0;
  const image=ring.querySelector('img');
  const glow=ring.querySelector('.core');
  function draw(t) {
    const dt=Math.min(65,t-last);
    if(dt>=16) {
      last=t;
      time+=dt*.001;
      if(meter && active)levels=spectrum(meter,volume,bins);
      const smooth=(a,b,attack,release)=>a+(b-a)*(1-Math.exp(-dt/(b>a?attack:release)));
      bass=smooth(bass,levels[0],180,640);
      middle=smooth(middle,levels[1],78,380);
      air=smooth(air,levels[2],55,300);
      const breath=.5-.5*Math.cos(time*.91);
      const drive=.56*bass+.34*middle+.10*air;
      const shine=.56*middle+.44*air;
      if(paint)paint(time,drive,shine);
      image.style.scale=(.988+.033*breath+.044*drive).toFixed(4);
      image.style.opacity=((paint ? .69 : .89)+.07*breath+.18*shine).toFixed(3);
      glow.style.setProperty('--halo',(.12+.16*breath+.52*drive).toFixed(3));
      if(active||middle>.008||bass>.008){
        for(let i=0;i<6;i++){
          const strength=i===0||i===4?bass:i===1||i===3?middle:air;
          const h=Math.min(10,Number(bars[0][i].dataset.h)*(1-.69*drive)+strength*(4.5+2.9*Math.sin(time*3.4+i*1.7)));
          for(const group of bars) {
            group[i].setAttribute('y1',(12-h).toFixed(2));
            group[i].setAttribute('y2',(12+h).toFixed(2));
          }
        }
      }
    }
    frame=requestAnimationFrame(draw);
  }
  function refresh() {
    cancelAnimationFrame(frame);
    const run=visible&&!document.hidden&&!motion.matches;
    ring.classList.toggle('resting',!run);
    send('visible',{run});
    if(!run) {
      if(motion.matches) {
        image.style.removeProperty('scale');
        image.style.removeProperty('opacity');
        for(const group of bars)for(const b of group) {
          b.setAttribute('y1',12-Number(b.dataset.h));
          b.setAttribute('y2',12+Number(b.dataset.h));
        }
      }
      return;
    }
    if(paint===undefined)init();
    last=performance.now();
    frame=requestAnimationFrame(draw);
  }
  motion.addEventListener('change',refresh);
  document.addEventListener('visibilitychange',refresh);
  new IntersectionObserver(([item])=>{
    visible=item.isIntersecting;
    refresh();
  }).observe(visual);
  refresh();
}
setupOrbit();
