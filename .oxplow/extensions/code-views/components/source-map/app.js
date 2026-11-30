(async function () {
  'use strict';
  const el = id => document.getElementById(id);
  function node(tag, value, className) {
    const item = document.createElement(tag);
    if (value) item.textContent = value;
    if (className) item.className = className;
    return item;
  }

  function connect() {
    if (window.oxplow) return window.oxplow.connect();
    // A paired host serves the entire bundle under the project prefix.
    const library = new URL('../../../component-lib/', window.location.href);
    const kit = document.createElement('link');
    kit.rel = 'stylesheet';
    kit.href = new URL('oxplow-kit.css', library).href;
    document.head.insertBefore(kit, document.querySelector('link[href="app.css"]'));
    return new Promise((resolve, reject) => {
      const script = document.createElement('script');
      script.src = new URL('oxplow-component.js', library).href;
      script.onload = () => resolve(window.oxplow.connect());
      script.onerror = () => reject(new Error('Could not load the Oxplow component library.'));
      document.head.append(script);
    });
  }

  try {
    const component = await connect();
    component.applyTheme();
    let selectedId;
    let selected;
    const groupButtons = new Map();

    function select(item) {
      groupButtons.get(selectedId)?.setAttribute('aria-pressed', 'false');
      selected = item;
      selectedId = item?.uri;
      groupButtons.get(selectedId)?.setAttribute('aria-pressed', 'true');
      el('inspector').hidden = !item;
      if (!item) return;
      const label = item.signature ? `${item.name} (${item.signature})` : item.name;
      el('definition').textContent = `${label} · ${groupButtons.get(selectedId)?.dataset.group ?? item.group_name}`;
      el('location').textContent = `${item.path}:${item.line}`;
    }

    function button(item, label, group) {
      const control = node('button', label, 'ox-button cell');
      control.type = 'button';
      control.dataset.group = group;
      control.title = `${item.name} in ${group} · ${item.path}:${item.line}`;
      control.setAttribute('aria-label', control.title);
      control.setAttribute('aria-pressed', 'false');
      control.addEventListener('click', () => select(item));
      groupButtons.set(item.uri, control);
      return control;
    }

    function matrix(trait, groups, methods) {
      const table = node('table', null, 'ox-table matrix');
      table.setAttribute('aria-label', `${trait} implementation matrix`);
      const heading = table.createTHead().insertRow();
      for (const label of ['Implementation', ...methods]) {
        const header = node('th', label);
        header.scope = 'col';
        heading.append(header);
      }
      const body = table.createTBody();
      for (const [group, definitions] of groups) {
        const name = group.startsWith('<') && group.endsWith(` as ${trait}>`)
          ? group.slice(1, -(` as ${trait}>`.length))
          : group;
        const row = body.insertRow();
        const header = node('th', name);
        header.scope = 'row';
        row.append(header);
        for (const method of methods) {
          const cell = row.insertCell();
          const matches = definitions.filter(item => item.name === method);
          for (const item of matches) cell.append(button(item, '✓', name));
          if (!matches.length) {
            cell.append(node('span', '—', 'ox-muted'));
            cell.title = 'No indexed definition in these results';
          }
        }
      }
      return table;
    }

    function fileGroups(groups) {
      return [...groups].map(([group, definitions]) => {
        const section = node('section', null, 'group');
        const labels = node('div', null, 'definitions');
        for (const item of definitions) labels.append(button(item, item.name, group));
        section.append(node('h3', group), labels);
        return section;
      });
    }

    function draw(run) {
      const { columns, rows, truncated } = run?.result ?? { columns: [], rows: [] };
      const items = rows.map(row => Object.fromEntries(columns.map((key, i) => [key, row[i]])));
      const params = run?.params ?? {};
      const trait = params.trait_name;
      const groups = new Map();
      for (const item of items) {
        if (!groups.has(item.group_name)) groups.set(item.group_name, []);
        groups.get(item.group_name).push(item);
      }
      const methods = [...new Set(items.map(item => item.name))].sort((a, b) => a.localeCompare(b));
      el('subject').textContent = trait || params.file?.split('/').pop() || 'Source map';
      el('summary').textContent = trait && items.length
        ? `${groups.size} implementation ${groups.size === 1 ? 'block' : 'blocks'} · ${methods.length} indexed ${methods.length === 1 ? 'method' : 'methods'}`
        : items.length ? `${items.length} indexed definitions` : '';
      el('status').textContent = items.length
        ? truncated ? 'Showing a partial result. Narrow the filters to see more.' : ''
        : 'No indexed definitions match. Enter a Rust trait, or clear it and enter a file path.';
      groupButtons.clear();
      const map = el('map');
      map.replaceChildren(...(items.length ? trait ? [matrix(trait, groups, methods)] : fileGroups(groups) : []));
      select(items.find(item => item.uri === selectedId) ?? items[0]);
    }

    el('open-source').addEventListener('click', () => {
      if (selected) component.navigate(selected.source).catch(error => {
        el('status').textContent = error.message || String(error);
      });
    });
    component.onUpdate(({ run }) => draw(run));
    draw(component.run);
  } catch (error) {
    el('status').textContent = error.message || String(error);
  }
})();
