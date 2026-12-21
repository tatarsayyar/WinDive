'use strict';

const examples = [...document.querySelectorAll('.prompt [aria-live] span')];
const next = document.querySelector('.prompt button');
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
window.addEventListener('hashchange',readHash);
readHash();
