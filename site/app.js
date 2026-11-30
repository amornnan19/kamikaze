(function () {
  'use strict';

  var timers = [];
  var term = document.getElementById('term');
  var sum = document.getElementById('sum');
  var hint = document.getElementById('hint');
  var status = document.getElementById('copy-status');
  var recRows = term ? term.querySelectorAll('.row[data-rec]') : [];
  var defaultHint = hint ? hint.textContent : '';

  var SUMMARY = {
    0: 'marked: 0',
    1: 'marked: 11 (619.2 M)',
    2: 'marked: 11 (619.2 M)',
    3: 'freed 619.2 M'
  };

  function setStep(step) {
    var i;
    term.classList.remove('step-1', 'step-2', 'step-3');
    if (step > 0) term.classList.add('step-' + step);
    sum.textContent = SUMMARY[step];
    hint.textContent = step === 2 ? 'delete 11 marked dirs (619.2 M)? y/n' : defaultHint;
    for (i = 0; i < recRows.length; i++) {
      recRows[i].querySelector('.c-mark').textContent = step >= 1 ? '[x]' : '[ ]';
    }
  }

  function startDemo() {
    var reduce = window.matchMedia && window.matchMedia('(prefers-reduced-motion: reduce)').matches;
    if (!term) return;
    if (reduce) {
      setStep(1);
      return;
    }
    [[1800, 1], [3400, 2], [4800, 3]].forEach(function (p) {
      timers.push(setTimeout(function () { setStep(p[1]); }, p[0]));
    });
  }

  function stopTimers() {
    timers.forEach(clearTimeout);
    timers = [];
  }

  function resetButton(button) {
    if (button._reset) clearTimeout(button._reset);
    button._reset = null;
    button.textContent = 'Copy';
    button.classList.remove('copied', 'failed');
  }

  function announce(message) {
    if (status) status.textContent = message;
  }

  function fallbackCopy(text, done, fail) {
    var ta = document.createElement('textarea');
    var ok = false;
    ta.value = text;
    ta.className = 'vh';
    document.body.appendChild(ta);
    ta.select();
    try {
      ok = document.execCommand('copy');
    } catch (e) { ok = false; }
    document.body.removeChild(ta);
    if (ok) done(); else fail();
  }

  function copyText(button) {
    var text = button.getAttribute('data-copy');
    function show(label, cls, message) {
      resetButton(button);
      button.textContent = label;
      button.classList.add(cls);
      announce(message);
      button._reset = setTimeout(function () {
        resetButton(button);
        announce('');
      }, 1800);
    }
    function done() { show('Copied', 'copied', 'Copied to clipboard'); }
    function fail() { show('Copy failed', 'failed', 'Copy failed, select the command and copy it by hand'); }
    if (navigator.clipboard && navigator.clipboard.writeText) {
      navigator.clipboard.writeText(text).then(done, function () { fallbackCopy(text, done, fail); });
    } else {
      fallbackCopy(text, done, fail);
    }
  }

  function init() {
    var buttons = document.querySelectorAll('button.copy');
    var i;
    for (i = 0; i < buttons.length; i++) {
      buttons[i].addEventListener('click', function (e) { copyText(e.currentTarget); });
    }
    startDemo();
  }

  window.addEventListener('pagehide', function () {
    var buttons = document.querySelectorAll('button.copy');
    var i;
    stopTimers();
    for (i = 0; i < buttons.length; i++) resetButton(buttons[i]);
    announce('');
  });

  // Back/forward cache restore: the page comes back frozen, so play the demo again from the start.
  window.addEventListener('pageshow', function (e) {
    if (!e.persisted || !term) return;
    stopTimers();
    setStep(0);
    startDemo();
  });

  init();
})();
