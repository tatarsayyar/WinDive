'use strict';
const bars = document.querySelector('.wave');
for (let i = 0; i < 65; i++) {
  const x = (i - 32) / 32;
  const bar = document.createElement('i');
  bar.style.height = (2 + 93 * (1 - x * x) * (.5 + .5 * Math.cos(10 * x) ** 2) * (.3 + .7 * Math.sin(i * 7.1) ** 2)) + '%';
  bar.style.animationDelay = -i / 9 + 's';
  bars.append(bar);
}
const examples = document.querySelector('.examples');
const buttons = [...examples.querySelectorAll('button')];
const panels = [...document.querySelector('.output').children];
buttons.forEach((button, index) => button.addEventListener('click', () => {
  buttons.forEach((b, i) => {
    b.setAttribute('aria-pressed', String(i === index));
    panels[i].hidden = i !== index;
  });
  document.querySelector('#caption').textContent = button.textContent;
  document.querySelector('#phrase').textContent = button.dataset.phrase;
}));
examples.hidden = false;
document.querySelectorAll('a[hreflang]').forEach(a => a.addEventListener('click', () => {
  try { localStorage.setItem('windive-language', a.hreflang); } catch {}
}));
