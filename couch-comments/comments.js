const CouchComments = (() => {
  const CSS = __COUCH_COMMENTS_CSS__;
  const ICONS = {
    bubble: '<path d="M4 5h16v11H10l-4 4v-4H4z"/>',
    check: '<path d="M5 12.5l4.5 4.5L19 7.5"/>',
    more: '<path d="M5 12h.01M12 12h.01M19 12h.01"/>',
    fold: '<path d="M6 15l6-6 6 6"/>',
    close: '<path d="M6 6l12 12M18 6L6 18"/>',
  };
  const TURN = { waiting: '반영 대기', answered: '답변 도착', done: '해결됨' };
  const FOLD_STORE = 'threadFold';
  const CAN_HOVER = window.matchMedia('(hover: hover)').matches;

  const el = (tag, attrs = {}, ...kids) => {
    const node = document.createElement(tag);
    for (const [k, v] of Object.entries(attrs)) {
      if (v === undefined || v === null || v === false) continue;
      if (k === 'class') node.className = v;
      else if (k === 'text') node.textContent = v;
      else if (k.startsWith('on')) node.addEventListener(k.slice(2), v);
      else node.setAttribute(k, v === true ? '' : v);
    }
    for (const kid of kids.flat()) if (kid !== null && kid !== undefined && kid !== false) node.append(kid);
    return node;
  };
  const icon = (name, size = 16) => {
    const box = document.createElement('template');
    box.innerHTML = `<svg width="${size}" height="${size}" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="${name === 'more' ? 3 : 2}" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">${ICONS[name]}</svg>`;
    return box.content.firstChild;
  };
  const store = {
    get: (key) => { try { return localStorage.getItem(key); } catch { return null; } },
    set: (key, value) => { try { if (value) localStorage.setItem(key, value); else localStorage.removeItem(key); } catch {} },
  };
  const fmtTime = (iso) => {
    const date = new Date(iso);
    if (Number.isNaN(date.getTime())) return '';
    return date.toLocaleString('ko-KR', { month: 'numeric', day: 'numeric', hour: '2-digit', minute: '2-digit', hourCycle: 'h23' });
  };
  const fit = (ta) => {
    ta.style.height = 'auto';
    ta.style.height = `${ta.scrollHeight + ta.offsetHeight - ta.clientHeight}px`;
  };
  const failText = (error) => (error?.code === 'quota_exceeded'
    ? '저장 공간이 가득 찼습니다. 해결된 코멘트를 지운 뒤 다시 저장해 주세요.'
    : `저장하지 못했습니다(${error?.code || '오류'}). 다시 눌러 주세요.`);

  // update 가 replyMap 을 키 단위로 병합하므로 답글 하나를 쓸 때 기존 답글을 보내지 않는다. 지운 답글은 null 로 남는다.
  function normalize(raw) {
    const legacy = Array.isArray(raw.replies) ? raw.replies.map((r, i) => ({ ...r, src: 'array', index: i, order: i })) : [];
    const mapped = Object.entries(raw.replyMap && typeof raw.replyMap === 'object' ? raw.replyMap : {})
      .map(([key, r], i) => ({ ...r, src: 'map', key, order: legacy.length + i }));
    const replies = [...legacy, ...mapped]
      .filter((r) => typeof r.body === 'string')
      .sort((a, b) => String(a.at || '').localeCompare(String(b.at || '')) || a.order - b.order);
    return { ...raw, raw, replies };
  }
  function withPatch(c, patch) {
    const raw = { ...c.raw, ...patch };
    if (patch.replyMap) raw.replyMap = { ...(c.raw.replyMap || {}) };
    for (const [key, r] of Object.entries(patch.replyMap || {})) raw.replyMap[key] = r === null ? null : { ...(c.raw.replyMap?.[key] || {}), ...r };
    return normalize(raw);
  }
  function replyPatch(c, r, change) {
    if (r.src === 'map') return { replyMap: { [r.key]: change } };
    const list = Array.isArray(c.raw.replies) ? c.raw.replies : [];
    return { replies: change === null ? list.filter((_, j) => j !== r.index) : list.map((x, j) => (j === r.index ? { ...x, ...change } : x)) };
  }
  const replyId = (r) => (r.src === 'map' ? `m:${r.key}` : `a:${r.index}`);
  const newReplyKey = () => 'u' + Date.now().toString(36) + Math.random().toString(36).slice(2, 6);
  const turnOf = (c) => {
    if (c.done) return 'done';
    const last = c.replies.at(-1);
    return last && (last.by || 'Claude') === 'Claude' ? 'answered' : 'waiting';
  };
  const chip = (c) => el('span', { class: `cc-chip ${turnOf(c)}`, text: TURN[turnOf(c)] });

  function toast(text) {
    document.querySelector('.cc-toast')?.remove();
    const node = el('div', { class: 'cc-toast', role: 'status', text });
    document.body.append(node);
    setTimeout(() => node.remove(), 5000);
  }

  // host: db(), comments(), canWrite(), repaint(), author?() -> {by, uid?}, nameOf?(entry), canEdit?(entry), canDelete?(entry), foldResolved?
  function create(host) {
    if (!document.getElementById('cc-style')) document.head.append(el('style', { id: 'cc-style', text: CSS }));
    let editing = null;
    let composer = null;
    let folded = new Set();
    try { folded = new Set(JSON.parse(store.get(FOLD_STORE) || '[]')); } catch {}
    const opened = new Set();
    const author = () => host.author?.() ?? { by: '나' };
    const nameOf = (entry, fallback) => host.nameOf?.(entry) ?? (entry.by || fallback);
    const canEdit = (entry) => host.canEdit?.(entry) ?? true;
    const canDelete = (entry) => host.canDelete?.(entry) ?? canEdit(entry);
    const collection = () => host.db().collection('comments');
    const latest = (c) => host.comments().find((x) => x.id === c.id) || c;

    const foldKey = (list) => list.map((c) => c.id).sort().join(',');
    const isFolded = (list) => {
      const key = foldKey(list);
      if (opened.has(key)) return false;
      return folded.has(key) || (host.foldResolved === true && list.every((c) => c.done));
    };
    const setFolded = (list, value) => {
      const key = foldKey(list);
      if (value) { folded.add(key); opened.delete(key); } else { folded.delete(key); opened.add(key); }
      store.set(FOLD_STORE, JSON.stringify([...folded]));
    };

    async function write(action, failed) {
      try { await action(); } catch (error) { toast(`${failed}(${error?.code || '오류'}).`); }
    }
    const remove = (c) => write(() => collection().doc(c.id).delete(), '코멘트를 지우지 못했습니다');
    const removeReply = (c, r) => write(() => collection().doc(c.id).update(replyPatch(latest(c), r, null)), '답글을 지우지 못했습니다');
    const toggleDone = (c) => write(
      () => collection().doc(c.id).update(c.done ? { done: false } : { done: true, doneAt: new Date().toISOString() }),
      '상태를 바꾸지 못했습니다',
    );

    function deleteButton(onDelete) {
      const button = el('button', { class: 'cc-btn', type: 'button' }, '삭제');
      button.addEventListener('click', () => {
        if (button.dataset.arm) { onDelete(); return; }
        button.dataset.arm = '1';
        button.textContent = '한 번 더 눌러 삭제';
        button.classList.add('armed');
        setTimeout(() => { delete button.dataset.arm; button.textContent = '삭제'; button.classList.remove('armed'); }, 3000);
      });
      return button;
    }
    // 메뉴는 떠 있는 창이 아니라 줄로 편다. diff 상자가 overflow: hidden 이라 떠 있는 창은 잘린다.
    function moreMenu(entry, label, onEdit, onDelete) {
      if (!canEdit(entry) && !canDelete(entry)) return null;
      const row = el('div', { class: 'cc-acts', hidden: true },
        canEdit(entry) ? el('button', { class: 'cc-btn', type: 'button', onclick: onEdit }, '수정') : null,
        canDelete(entry) ? deleteButton(onDelete) : null);
      const button = el('button', { class: 'cc-icon', type: 'button', 'aria-label': label, 'aria-expanded': 'false', onclick: () => {
        row.hidden = !row.hidden;
        button.setAttribute('aria-expanded', String(!row.hidden));
      } }, icon('more'));
      return { button, row };
    }
    function head(entry, fallback, ...tail) {
      const when = `${fmtTime(entry.at)}${entry.editedAt ? ' · 수정됨' : ''}`;
      return el('div', { class: 'cc-head' }, el('span', { class: 'cc-who', text: nameOf(entry, fallback) }), el('span', { class: 'cc-when', text: when }), el('span', { class: 'cc-gap' }), ...tail);
    }

    function replies(c, { onEdit, slot } = {}) {
      return c.replies.map((r) => {
        const kind = (r.by || 'Claude') === 'Claude' ? ' claude' : '';
        if (slot && slot.id === replyId(r)) return el('div', { class: `cc-reply${kind}` }, head(r, 'Claude'), ...slot.nodes);
        const menu = onEdit ? moreMenu(r, '답글 더 보기', () => onEdit(r), () => removeReply(c, r)) : null;
        return el('div', { class: `cc-reply${kind}` }, head(r, 'Claude', menu?.button), el('div', { class: 'cc-body', text: r.body }), menu?.row);
      });
    }

    function textForm({ value, label, placeholder, saveLabel, onInput, onCancel, onSave }) {
      const ta = el('textarea', { 'aria-label': label, placeholder });
      ta.value = value;
      const err = el('div', { class: 'cc-err', role: 'alert', hidden: true });
      const save = el('button', { class: 'cc-btn primary', type: 'button' }, saveLabel);
      const cancel = el('button', { class: 'cc-btn', type: 'button', onclick: onCancel }, '취소');
      ta.addEventListener('input', () => { fit(ta); onInput(ta.value); });
      ta.addEventListener('keydown', (e) => {
        // 한글 조합 중 Enter 는 조합 확정이다.
        if (e.isComposing) return;
        if (e.key === 'Enter' && (e.shiftKey || e.metaKey || e.ctrlKey)) { e.preventDefault(); save.click(); }
        else if (e.key === 'Escape' && !ta.value.trim()) onCancel();
      });
      save.addEventListener('click', async () => {
        const body = ta.value.trim();
        if (!body) { ta.focus(); return; }
        save.disabled = true;
        save.textContent = '저장 중';
        const error = await onSave(body);
        if (!error) return;
        err.hidden = false;
        err.textContent = failText(error);
        save.disabled = false;
        save.textContent = saveLabel;
      });
      const focus = () => { fit(ta); ta.focus(); ta.setSelectionRange(ta.value.length, ta.value.length); };
      return { ta, focus, nodes: [ta, err, el('div', { class: 'cc-acts end' }, el('span', { class: 'cc-hint' }, el('kbd', { text: 'Shift + Enter' }), el('span', { text: '저장' })), cancel, save)] };
    }

    function itemEditor(c, view) {
      const { mode, reply } = editing;
      const target = mode === 'reply-edit' ? c.replies.find((r) => replyId(r) === reply) : null;
      const before = mode === 'edit' ? c.body : target?.body;
      let node;
      const close = (next) => { editing = null; node.replaceWith(itemView(next, view)); };
      const form = textForm({
        value: editing.draft,
        label: mode === 'reply' ? '답글' : mode === 'edit' ? '코멘트 수정' : '답글 수정',
        placeholder: mode === 'reply' && c.done ? '답글을 달면 다시 열립니다.' : null,
        saveLabel: mode === 'reply' ? '답글 달기' : '저장',
        onInput: (draft) => { if (editing?.id === c.id) editing.draft = draft; },
        onCancel: () => close(c),
        onSave: async (body) => {
          if (body === before) { close(c); return null; }
          // 쓰기 직후 스냅샷이 스레드를 다시 그릴 때 같은 글이 담긴 편집기가 되살아나지 않도록 먼저 편집을 끝낸다.
          const saved = editing;
          editing = null;
          const now = new Date().toISOString();
          const current = latest(c);
          const patch = mode === 'reply'
            ? { replyMap: { [newReplyKey()]: { ...author(), body, at: now } }, done: false }
            : mode === 'edit' ? { body, editedAt: now } : replyPatch(current, target, { body, editedAt: now });
          try {
            await collection().doc(c.id).update(patch);
            if (node.isConnected) node.replaceWith(itemView(withPatch(current, patch), view));
            return null;
          } catch (error) {
            editing = { ...saved, draft: body };
            if (!node.isConnected) { toast(failText(error)); host.repaint(); }
            return error;
          }
        },
      });
      const bodyEl = el('div', { class: 'cc-body', text: c.body });
      const kids = mode === 'reply'
        ? [head(c, '나', chip(c)), bodyEl, ...replies(c), ...form.nodes]
        : mode === 'edit'
          ? [head(c, '나', chip(c)), ...form.nodes, ...replies(c)]
          : [head(c, '나', chip(c)), bodyEl, ...replies(c, { slot: { id: reply, nodes: form.nodes } })];
      node = el('div', { class: 'cc-item editing' }, ...kids);
      return { node, focus: form.focus };
    }

    function itemView(c, view) {
      const writable = host.canWrite();
      const orig = view.orig?.(c);
      let node;
      // iOS 는 누른 동작 안에서 바로 focus 해야 키보드를 띄운다.
      const edit = (next) => {
        editing = { id: c.id, ...next };
        const editor = itemEditor(c, view);
        node.replaceWith(editor.node);
        editor.focus();
        editor.node.scrollIntoView({ block: 'nearest' });
      };
      const menu = writable ? moreMenu(c, '코멘트 더 보기', () => edit({ mode: 'edit', draft: c.body }), () => remove(c)) : null;
      node = el('div', { class: `cc-item${c.done ? ' done' : ''}`, 'data-id': c.id },
        head(c, '나', chip(c), menu?.button, view.foldButton?.()),
        menu?.row,
        orig ? el('div', { class: `cc-orig${orig.code ? ' code' : ''}` }, orig.label, el('q', { text: orig.text || ' ' })) : null,
        el('div', { class: 'cc-body', text: c.body }),
        ...replies(c, writable ? { onEdit: (r) => edit({ mode: 'reply-edit', reply: replyId(r), draft: r.body }) } : {}),
        writable ? el('div', { class: 'cc-acts' },
          el('button', { class: 'cc-btn', type: 'button', onclick: () => edit({ mode: 'reply', draft: '' }) }, '답글'),
          el('button', { class: 'cc-btn', type: 'button', onclick: () => toggleDone(c) }, c.done ? '다시 열기' : '해결')) : null);
      return node;
    }

    // title: 스레드 위 설명, orig(c): {label, text, code?} 원래 내용, onFold: 있으면 첫 항목에 접기 단추
    function thread(list, { title, orig, onFold } = {}) {
      const box = el('div', { class: 'cc cc-thread', onclick: (e) => e.stopPropagation(), onkeydown: (e) => e.stopPropagation() });
      if (title) box.append(el('div', { class: 'cc-title', text: title }));
      [...list].sort((a, b) => String(a.at).localeCompare(String(b.at))).forEach((c, i) => {
        const foldButton = onFold && i === 0
          ? () => el('button', { class: 'cc-icon', type: 'button', 'aria-label': '코멘트 접기', title: '접기', onclick: onFold }, icon('fold'))
          : null;
        const view = { orig, foldButton };
        if (editing?.id !== c.id) { box.append(itemView(c, view)); return; }
        const editor = itemEditor(c, view);
        box.append(editor.node);
        setTimeout(editor.focus);
      });
      return box;
    }

    function badge(list, onOpen) {
      const open = list.filter((c) => !c.done).length;
      return el('button', { type: 'button', class: `cc-badge ${open ? 'open' : 'done'}`, 'aria-label': `${open ? '열린' : '해결된'} 코멘트 ${open || list.length}개 펼치기`,
        onclick: (e) => { e.stopPropagation(); onOpen(); } }, icon(open ? 'bubble' : 'check', 13), String(open || list.length));
    }

    function closeComposer() {
      composer?.node.remove();
      composer = null;
    }
    // data: 코멘트 문서에 함께 저장할 위치 정보, place(node): 입력창을 화면에 넣는 함수
    function compose({ key, title, data, place }) {
      if (composer && !composer.node.isConnected) composer = null;
      if (composer) {
        const same = composer.key === key;
        if (composer.form.ta.value.trim() && !same) {
          composer.node.scrollIntoView({ block: 'center' });
          composer.form.ta.focus();
          toast('쓰던 코멘트가 있습니다. 저장하거나 취소해 주세요.');
          return;
        }
        closeComposer();
        if (same) return;
      }
      if (!host.db()) { toast('코멘트 저장소에 연결되지 않아 지금은 코멘트를 남길 수 없습니다.'); return; }
      if (!host.canWrite()) { toast('이 화면에서는 코멘트를 쓸 권한이 없습니다.'); return; }
      const draftKey = `cmtDraft:${location.pathname}:${key}`;
      const node = el('div', { class: 'cc cc-composer', onclick: (e) => e.stopPropagation(), onkeydown: (e) => e.stopPropagation() });
      const form = textForm({
        value: store.get(draftKey) || '',
        label: '코멘트',
        placeholder: '무엇을 바꾸면 좋을지 적어 주세요.',
        saveLabel: '저장',
        onInput: (draft) => store.set(draftKey, draft),
        onCancel: () => { store.set(draftKey, ''); closeComposer(); },
        onSave: async (body) => {
          try {
            await collection().add({ ...data, ...(author().uid ? { uid: author().uid } : {}), body, at: new Date().toISOString(), done: false });
            store.set(draftKey, '');
            if (composer?.node === node) closeComposer(); else node.remove();
            return null;
          } catch (error) { return error; }
        },
      });
      if (title) node.append(el('div', { class: 'cc-title', text: title }));
      node.append(...form.nodes);
      place(node);
      composer = { key, node, form };
      form.focus();
      node.scrollIntoView({ block: 'nearest' });
    }

    return { thread, badge, replies, compose, closeComposer, isFolded, setFolded };
  }

  return { create, normalize, turnOf, chip, icon, el, toast, fmtTime, CAN_HOVER };
})();
