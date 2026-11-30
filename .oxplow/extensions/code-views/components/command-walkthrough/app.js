(function () {
  'use strict';
  const el = id => document.getElementById(id);
  const say = error => { el('status').textContent = error.message || String(error); };

  function connect() {
    if (window.oxplow) return window.oxplow.connect();
    // A paired host serves the entire bundle under the project prefix.
    const library = new URL('../../../component-lib/', window.location.href);
    const kit = document.createElement('link');
    kit.rel = 'stylesheet';
    kit.href = new URL('oxplow-kit.css', library).href;
    document.head.append(kit);
    return new Promise((resolve, reject) => {
      const script = document.createElement('script');
      script.src = new URL('oxplow-component.js', library).href;
      script.onload = () => resolve(window.oxplow.connect());
      script.onerror = () => reject(new Error('Could not load the Oxplow component library.'));
      document.head.append(script);
    });
  }

  connect().then(component => {
    component.applyTheme();
    let steps = [], options = [], selected = '', step = 0, local = {};
    let view = component.viewParams;
    const hosted = view !== null;
    function commit(patch) {
      if (hosted) return component.setViewParams(patch).catch(say);
      local = { ...local, ...patch }; draw(component.run);
    }
    function move(index) { if (steps.length) commit({ step: String(Math.max(0, Math.min(steps.length - 1, index))) }); }
    function draw(run) {
      const result = run.result || { columns: [], rows: [] };
      const rows = result.rows.map(row => Object.fromEntries(result.columns.map((key, i) => [key, row[i]])));
      options = rows.filter(row => row.kind === 'option');
      const params = hosted ? view : { ...(run.params || {}), ...local };
      selected = params.run_id || (options[0] && options[0].run_id) || '';
      steps = rows.filter(row => row.kind !== 'option' && row.run_id === selected);
      step = Math.max(0, Math.min(steps.length - 1, Number.parseInt(params.step, 10) || 0));
      const focusStep = el('steps').contains(document.activeElement) && document.activeElement !== el('steps');
      el('runs').replaceChildren(...options.map(row => {
        const option = document.createElement('option'); option.value = row.run_id; option.textContent = row.title; option.selected = row.run_id === selected; return option;
      }));
      el('empty').hidden = steps.length > 0;
      el('steps').replaceChildren(...steps.map((row, index) => {
        const li = document.createElement('li'), button = document.createElement('button');
        button.className = 'ox-button'; button.textContent = row.title;
        if (index === step) button.setAttribute('aria-current', 'step');
        button.addEventListener('click', () => move(index)); li.append(button); return li;
      }));
      if (focusStep) el('steps').querySelector('[aria-current="step"]')?.focus();
      const row = steps[step];
      el('heading').textContent = row ? row.title : 'No recorded run';
      el('detail').textContent = row ? row.detail : 'Choose a recorded SQL query run.';
      el('scope').textContent = '';
      if (row) {
        el('scope').textContent = row.kind === 'authored'
          ? 'Authored code walkthrough · current source'
          : 'Recorded evidence · command run';
      }
      el('open').disabled = !row || !row.uri;
      el('open').textContent = row && row.kind === 'authored' ? 'Open current source' : 'Open recorded evidence';
      el('position').textContent = steps.length ? `${step + 1} / ${steps.length}` : '0 / 0';
      el('previous').disabled = step <= 0; el('next').disabled = step >= steps.length - 1;
      el('other-run').disabled = options.length < 2;
      el('text-evidence').replaceChildren(...steps.map(row => {
        const tr = document.createElement('tr');
        for (const text of [row.title, `${row.kind}: ${row.detail}`]) { const td = document.createElement('td'); td.textContent = text; tr.append(td); }
        return tr;
      }));
    }
    function pick(runId) {
      commit({ run_id: runId, step: '0' });
    }
    el('runs').addEventListener('change', event => pick(event.target.value));
    el('other-run').addEventListener('click', () => { const other = options.find(row => row.run_id !== selected); if (other) pick(other.run_id); });
    el('previous').addEventListener('click', () => move(step - 1));
    el('next').addEventListener('click', () => move(step + 1));
    el('steps').addEventListener('keydown', event => { if (event.key === 'ArrowRight' || event.key === 'ArrowLeft') { event.preventDefault(); move(step + (event.key === 'ArrowRight' ? 1 : -1)); } });
    el('open').addEventListener('click', () => { const row = steps[step]; if (row && row.uri) component.navigate(row.uri).catch(say); });
    component.onViewParams(params => {
      view = params;
      if (hosted) draw(component.run);
    });
    component.onUpdate(({ run }) => { if (run) draw(run); });
    draw(component.run);
  }).catch(say);
})();
