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

// The equalizers are controls, not audio inputs. Keep the music running in other tabs.
function setupOrbit() {
  const buttons = [...document.querySelectorAll('[data-orbit]')];
  if (!buttons.length) return;
  const ru = document.documentElement.lang==='ru';
  const ring=document.querySelector('.orb img');
  const caption=document.querySelector('.prompt small');
  const original=caption.textContent;
  const reduced=matchMedia('(prefers-reduced-motion: reduce)');
  const bars=buttons.map(b=>[...b.querySelectorAll('line')]);
  let frame, effect, meter, active=false;
  function resetMotion() {
    cancelAnimationFrame(frame);
    effect?.cancel();
    effect=null;
    for (const group of bars) for(const bar of group) {
      bar.setAttribute('y1',12-bar.dataset.h);
      bar.setAttribute('y2',12+Number(bar.dataset.h));
    }
  }
  function pulse() {
    resetMotion();
    if (!meter || reduced.matches || document.hidden || !active) return;
    if (ring.animate) {
      effect=ring.animate([{scale:'1',filter:'brightness(1)'},{scale:'1.079',filter:'brightness(1.43)'}],
        {duration:1000,fill:'both'});
      effect.pause();
    }
    const samples=new Float32Array(meter.fftSize), levels=new Float32Array(6);
    let last=performance.now(), level=0;
    function draw(t) {
      const dt=Math.min(100,t-last);
      if(dt>=16) {
        meter.getFloatTimeDomainData(samples);
        let peak=0;
        for(let i=0;i<6;i++) {
          let energy=0;
          for(let j=i*160;j<(i+1)*160;j++)energy+=samples[j]*samples[j];
          const target=Math.min(1,Math.sqrt(energy/160)*23);
          peak+=target/6;
          levels[i]+=(target-levels[i])*(1-Math.exp(-dt/(target>levels[i]?38:145)));
          const h=1+levels[i]*(5.6+2.8*Math.sin(t*.004+i*1.63));
          for(const group of bars) {
            group[i].setAttribute('y1',(12-h).toFixed(2));
            group[i].setAttribute('y2',(12+h).toFixed(2));
          }
        }
        level+=(peak-level)*(1-Math.exp(-dt/(peak>level?33:135)));
        if(effect)effect.currentTime=level*1000;
        last=t;
      }
      frame=requestAnimationFrame(draw);
    }
    frame=requestAnimationFrame(draw);
  }
  function change(state, analyser) {
    meter=analyser;
    active=state==='playing'||state==='loading';
    for(const button of buttons) {
      button.disabled=false;
      button.title=active?(ru?'Остановить «Орбиту»':'Stop Orbit'):(ru?'Послушать «Орбиту»':'Play Orbit');
      button.setAttribute('aria-label',button.title);
    }
    document.querySelector('.visual').classList.toggle('sounding',active);
    caption.textContent=active?(ru?'♫ Орбита · Нажмите ещё раз, чтобы остановить':'♫ Orbit · Press again to stop'):original;
    if(state==='error')caption.textContent=ru?'Не удалось включить звук':'Audio unavailable';
    if(state==='playing')pulse();
    else if(state!=='fading')resetMotion();
  }
  const player=window.createOrbit?.(change);
  if(!player)return;
  change('idle');
  if ('requestIdleCallback' in window) requestIdleCallback(window.createOrbit.preload,{timeout:1500});
  buttons.forEach(b=>b.addEventListener('click',()=>active?player.pause():player.play(.72)));
  document.addEventListener('keydown',e=>{if(e.key==='Escape' && active)player.pause()});
  reduced.addEventListener('change',pulse);
  document.addEventListener('visibilitychange',pulse);
  window.addEventListener('pagehide',()=>{if(active)player.pause()});
}
setupOrbit();
