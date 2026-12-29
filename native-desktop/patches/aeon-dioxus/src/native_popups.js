/* Compact Aeon-styled tooltips and <select> popovers for WebKitGTK / browser WebViews.
 * Replaces oversized native GTK system popups while preserving semantic HTML
 * (<select>/<optgroup>/<option>, title attributes, keyboard navigation, and onchange handlers). */
(function () {
  if (typeof window === 'undefined' || typeof document === 'undefined') return;
  if (window.__aeonNativePopupsInstalled) return;
  window.__aeonNativePopupsInstalled = true;

  const MARGIN = 6;
  const MENU_MARGIN = 8;
  const HOVER_DELAY = 360;
  const QUICK_DELAY = 120;
  const QUICK_WINDOW = 260;

  let tipEl = null;
  let tipTarget = null;
  let tipTimer = null;
  let lastTipHideAt = 0;

  let openSelect = null;
  let menuBackdrop = null;
  let menuPopover = null;
  let menuButtons = [];
  let activeIndex = -1;
  let handledMouseDownAt = 0;

  function getPortalHost(el) {
    if (el && el.nodeType === 1 && typeof el.closest === 'function') {
      const themed = el.closest('[data-aeon-theme]');
      if (themed) return themed;
    }
    return document.querySelector('[data-aeon-theme]') || document.body;
  }

  function ensureTip(target) {
    const host = getPortalHost(target);
    if (!tipEl) {
      tipEl = document.createElement('div');
      tipEl.setAttribute('data-aeon-scope', 'tooltip');
      tipEl.setAttribute('data-aeon-part', 'content');
      tipEl.setAttribute('data-aeon-native-popup', 'true');
      tipEl.setAttribute('data-aeon-state', 'closed');
      tipEl.setAttribute('role', 'tooltip');
    }
    if (tipEl.parentNode !== host) {
      host.appendChild(tipEl);
    }
    return tipEl;
  }

  function scrubTitle(el) {
    if (!el || el.nodeType !== 1) return '';
    if (el.hasAttribute('title')) {
      const raw = el.getAttribute('title') || '';
      el.removeAttribute('title');
      if (raw.trim()) el.setAttribute('data-aeon-title', raw);
      else el.removeAttribute('data-aeon-title');
    }
    return el.getAttribute('data-aeon-title') || '';
  }

  function findTooltipTarget(node) {
    let cur = node && node.nodeType === 1 ? node : node && node.parentElement ? node.parentElement : null;
    let found = null;
    while (cur && cur.nodeType === 1) {
      const text = scrubTitle(cur);
      if (!found && text.trim()) found = cur;
      cur = cur.parentElement;
    }
    return found;
  }

  function hideTip() {
    if (tipTimer !== null) {
      clearTimeout(tipTimer);
      tipTimer = null;
    }
    if (tipEl && tipEl.getAttribute('data-aeon-state') === 'open') {
      tipEl.setAttribute('data-aeon-state', 'closed');
      lastTipHideAt = Date.now();
    }
    tipTarget = null;
  }

  function showTip(target) {
    if (openSelect || !target || !target.isConnected) {
      hideTip();
      return;
    }
    const text = scrubTitle(target).trim();
    if (!text) {
      hideTip();
      return;
    }
    const rect = target.getBoundingClientRect();
    if (rect.width === 0 && rect.height === 0) {
      hideTip();
      return;
    }
    const el = ensureTip(target);
    el.textContent = text;
    el.setAttribute('data-aeon-state', 'open');
    const tipRect = el.getBoundingClientRect();
    const vw = window.innerWidth;
    const vh = window.innerHeight;
    let top = rect.top - tipRect.height - MARGIN;
    if (top < MARGIN && rect.bottom + MARGIN + tipRect.height <= vh - MARGIN) {
      top = rect.bottom + MARGIN;
    }
    top = Math.max(MARGIN, Math.min(top, vh - tipRect.height - MARGIN));
    let left = rect.left + (rect.width - tipRect.width) / 2;
    left = Math.max(MARGIN, Math.min(left, vw - tipRect.width - MARGIN));
    el.style.left = Math.round(left) + 'px';
    el.style.top = Math.round(top) + 'px';
  }

  function scheduleTip(target, immediate) {
    if (openSelect) return;
    if (tipTarget === target && tipEl && tipEl.getAttribute('data-aeon-state') === 'open') {
      showTip(target);
      return;
    }
    if (tipTimer !== null) {
      clearTimeout(tipTimer);
      tipTimer = null;
    }
    tipTarget = target;
    const delay = immediate ? 80 : (Date.now() - lastTipHideAt < QUICK_WINDOW ? QUICK_DELAY : HOVER_DELAY);
    tipTimer = setTimeout(function () {
      tipTimer = null;
      if (tipTarget === target) showTip(target);
    }, delay);
  }

  function isCustomSelect(el) {
    return Boolean(el && el.tagName === 'SELECT' && !el.disabled && !el.multiple && !(el.size > 1));
  }

  function getAnchorRect(sel) {
    const style = window.getComputedStyle(sel);
    if (parseFloat(style.opacity || '1') === 0 && sel.parentElement) {
      return sel.parentElement.getBoundingClientRect();
    }
    return sel.getBoundingClientRect();
  }

  function closeMenu(restoreFocus) {
    const prev = openSelect;
    openSelect = null;
    menuButtons = [];
    activeIndex = -1;
    if (menuBackdrop && menuBackdrop.parentNode) menuBackdrop.parentNode.removeChild(menuBackdrop);
    if (menuPopover && menuPopover.parentNode) menuPopover.parentNode.removeChild(menuPopover);
    menuBackdrop = null;
    menuPopover = null;
    if (restoreFocus && prev && prev.isConnected && prev.tabIndex >= 0) {
      try { prev.focus({ preventScroll: true }); } catch (_) {}
    }
  }

  function setActiveIndex(idx) {
    if (!menuButtons.length) return;
    const next = ((idx % menuButtons.length) + menuButtons.length) % menuButtons.length;
    if (activeIndex >= 0 && menuButtons[activeIndex]) {
      menuButtons[activeIndex].removeAttribute('data-highlighted');
    }
    activeIndex = next;
    const btn = menuButtons[activeIndex];
    if (btn) {
      btn.setAttribute('data-highlighted', 'true');
      if (typeof btn.scrollIntoView === 'function') btn.scrollIntoView({ block: 'nearest' });
    }
  }

  function commitValue(sel, value) {
    closeMenu(false);
    if (sel.value !== value) {
      const desc = Object.getOwnPropertyDescriptor(HTMLSelectElement.prototype, 'value');
      if (desc && desc.set) desc.set.call(sel, value);
      else sel.value = value;
      sel.dispatchEvent(new Event('input', { bubbles: true }));
      sel.dispatchEvent(new Event('change', { bubbles: true }));
    }
    if (sel.isConnected && sel.tabIndex >= 0) {
      try { sel.focus({ preventScroll: true }); } catch (_) {}
    }
  }

  function buildOptionButton(sel, opt, disabled) {
    const btn = document.createElement('button');
    btn.type = 'button';
    btn.setAttribute('role', 'option');
    btn.setAttribute('data-aeon-scope', 'select');
    btn.setAttribute('data-aeon-part', 'item');
    btn.setAttribute('data-aeon-native-popup', 'true');
    const selected = opt.selected || opt.value === sel.value;
    btn.setAttribute('data-aeon-state', selected ? 'selected' : 'idle');
    btn.setAttribute('aria-selected', selected ? 'true' : 'false');
    btn.dataset.value = opt.value;
    btn.disabled = disabled;

    const label = document.createElement('span');
    label.setAttribute('data-aeon-scope', 'select');
    label.setAttribute('data-aeon-part', 'value');
    label.setAttribute('data-aeon-native-popup', 'true');
    label.textContent = opt.textContent || opt.label || opt.value;
    btn.appendChild(label);

    if (selected) {
      const check = document.createElement('span');
      check.setAttribute('data-aeon-scope', 'select');
      check.setAttribute('data-aeon-part', 'icon');
      check.setAttribute('data-aeon-native-popup', 'true');
      check.setAttribute('aria-hidden', 'true');
      check.textContent = '✓';
      btn.appendChild(check);
    }

    if (!disabled) {
      const myIdx = menuButtons.length;
      menuButtons.push(btn);
      btn.addEventListener('pointerenter', function () {
        setActiveIndex(myIdx);
      });
      btn.addEventListener('mousedown', function (ev) {
        ev.preventDefault();
        ev.stopPropagation();
      });
      btn.addEventListener('click', function (ev) {
        ev.preventDefault();
        ev.stopPropagation();
        commitValue(sel, opt.value);
      });
    }
    return btn;
  }

  function openMenu(sel) {
    hideTip();
    closeMenu(false);
    if (!isCustomSelect(sel)) return;

    openSelect = sel;
    menuButtons = [];
    activeIndex = -1;

    const host = getPortalHost(sel);

    const backdrop = document.createElement('div');
    backdrop.setAttribute('data-aeon-scope', 'select');
    backdrop.setAttribute('data-aeon-part', 'backdrop');
    backdrop.setAttribute('data-aeon-native-popup', 'true');
    backdrop.addEventListener('mousedown', function (ev) {
      ev.preventDefault();
      ev.stopPropagation();
      closeMenu(true);
    });

    const popover = document.createElement('div');
    popover.setAttribute('data-aeon-scope', 'select');
    popover.setAttribute('data-aeon-part', 'content');
    popover.setAttribute('data-aeon-native-popup', 'true');
    popover.setAttribute('role', 'listbox');
    const ariaLabel = sel.getAttribute('aria-label');
    if (ariaLabel) popover.setAttribute('aria-label', ariaLabel);

    let selectedIdx = -1;
    for (const child of Array.from(sel.children)) {
      if (child.tagName === 'OPTGROUP') {
        const groupLabel = child.getAttribute('label');
        if (groupLabel) {
          const heading = document.createElement('div');
          heading.setAttribute('data-aeon-scope', 'select');
          heading.setAttribute('data-aeon-part', 'group');
          heading.setAttribute('data-aeon-native-popup', 'true');
          heading.textContent = groupLabel;
          popover.appendChild(heading);
        }
        for (const opt of Array.from(child.children)) {
          if (opt.tagName !== 'OPTION') continue;
          const dis = Boolean(child.disabled || opt.disabled);
          const idxBefore = menuButtons.length;
          const btn = buildOptionButton(sel, opt, dis);
          if (!dis && (opt.selected || opt.value === sel.value)) selectedIdx = idxBefore;
          popover.appendChild(btn);
        }
      } else if (child.tagName === 'OPTION') {
        const dis = Boolean(child.disabled);
        const idxBefore = menuButtons.length;
        const btn = buildOptionButton(sel, child, dis);
        if (!dis && (child.selected || child.value === sel.value)) selectedIdx = idxBefore;
        popover.appendChild(btn);
      }
    }

    const anchor = getAnchorRect(sel);
    const vw = window.innerWidth;
    const vh = window.innerHeight;
    const maxW = Math.min(340, Math.max(140, vw - MENU_MARGIN * 2));
    const minW = Math.min(maxW, Math.max(Math.round(anchor.width), 148));
    popover.style.minWidth = minW + 'px';
    popover.style.maxWidth = maxW + 'px';

    host.appendChild(backdrop);
    host.appendChild(popover);
    menuBackdrop = backdrop;
    menuPopover = popover;

    const spaceBelow = Math.max(0, vh - anchor.bottom - MENU_MARGIN - 4);
    const spaceAbove = Math.max(0, anchor.top - MENU_MARGIN - 4);
    const capH = Math.min(280, Math.floor(vh * 0.5));
    let rect = popover.getBoundingClientRect();
    const openBelow = spaceBelow >= Math.min(rect.height, 160) || spaceBelow >= spaceAbove;
    const availH = Math.max(80, Math.min(capH, Math.floor(openBelow ? spaceBelow : spaceAbove)));
    popover.style.maxHeight = availH + 'px';
    rect = popover.getBoundingClientRect();

    let top = openBelow ? anchor.bottom + 4 : anchor.top - rect.height - 4;
    top = Math.max(MENU_MARGIN, Math.min(top, vh - rect.height - MENU_MARGIN));
    let left = Math.max(MENU_MARGIN, Math.min(anchor.left, vw - rect.width - MENU_MARGIN));
    popover.style.left = Math.round(left) + 'px';
    popover.style.top = Math.round(top) + 'px';

    if (selectedIdx >= 0) setActiveIndex(selectedIdx);
    else if (menuButtons.length > 0) setActiveIndex(0);
  }

  document.addEventListener('pointerover', function (e) {
    const target = findTooltipTarget(e.target);
    if (target) scheduleTip(target, false);
    else if (tipTarget) hideTip();
  }, true);

  document.addEventListener('pointerout', function (e) {
    if (!tipTarget) return;
    const rel = e.relatedTarget;
    if (!rel || !tipTarget.contains(rel)) hideTip();
  }, true);

  document.addEventListener('focusin', function (e) {
    const target = findTooltipTarget(e.target);
    if (target && target.matches && target.matches(':focus-visible')) {
      scheduleTip(target, true);
    }
  }, true);

  document.addEventListener('focusout', function () {
    hideTip();
  }, true);

  document.addEventListener('pointerdown', function () {
    hideTip();
  }, true);

  document.addEventListener('mousedown', function (e) {
    if (e.button !== 0) return;
    const el = e.target && e.target.nodeType === 1 ? e.target.closest('select') : null;
    if (!isCustomSelect(el)) return;
    e.preventDefault();
    e.stopPropagation();
    handledMouseDownAt = Date.now();
    if (openSelect === el) {
      closeMenu(true);
      return;
    }
    openMenu(el);
  }, true);

  document.addEventListener('click', function (e) {
    const el = e.target && e.target.nodeType === 1 ? e.target.closest('select') : null;
    if (!isCustomSelect(el)) return;
    e.preventDefault();
    e.stopPropagation();
    if (Date.now() - handledMouseDownAt < 400) return;
    if (openSelect === el) closeMenu(true);
    else openMenu(el);
  }, true);

  document.addEventListener('keydown', function (e) {
    hideTip();
    if (openSelect) {
      if (e.key === 'Escape') {
        e.preventDefault();
        e.stopPropagation();
        closeMenu(true);
      } else if (e.key === 'Tab') {
        closeMenu(false);
      } else if (e.key === 'ArrowDown') {
        e.preventDefault();
        e.stopPropagation();
        setActiveIndex(activeIndex < 0 ? 0 : activeIndex + 1);
      } else if (e.key === 'ArrowUp') {
        e.preventDefault();
        e.stopPropagation();
        setActiveIndex(activeIndex < 0 ? menuButtons.length - 1 : activeIndex - 1);
      } else if (e.key === 'Home') {
        e.preventDefault();
        e.stopPropagation();
        setActiveIndex(0);
      } else if (e.key === 'End') {
        e.preventDefault();
        e.stopPropagation();
        setActiveIndex(menuButtons.length - 1);
      } else if (e.key === 'Enter' || e.key === ' ') {
        e.preventDefault();
        e.stopPropagation();
        if (activeIndex >= 0 && menuButtons[activeIndex]) {
          commitValue(openSelect, menuButtons[activeIndex].dataset.value || '');
        }
      } else if (e.key.length === 1 && !e.ctrlKey && !e.metaKey && !e.altKey) {
        const ch = e.key.toLowerCase();
        const start = activeIndex >= 0 ? activeIndex + 1 : 0;
        for (let i = 0; i < menuButtons.length; i++) {
          const idx = (start + i) % menuButtons.length;
          const text = (menuButtons[idx].textContent || '').trim().toLowerCase();
          if (text.startsWith(ch)) {
            setActiveIndex(idx);
            break;
          }
        }
      }
      return;
    }
    const active = document.activeElement;
    if (isCustomSelect(active) && (e.key === ' ' || e.key === 'Enter' || e.key === 'ArrowDown' || e.key === 'ArrowUp')) {
      e.preventDefault();
      e.stopPropagation();
      openMenu(active);
    }
  }, true);

  document.addEventListener('scroll', function (e) {
    hideTip();
    if (openSelect && menuPopover && e.target !== menuPopover && !menuPopover.contains(e.target)) {
      closeMenu(false);
    }
  }, true);

  window.addEventListener('wheel', hideTip, { passive: true });
  window.addEventListener('resize', function () {
    hideTip();
    if (openSelect) closeMenu(false);
  });
  window.addEventListener('blur', function () {
    hideTip();
    if (openSelect) closeMenu(false);
  });
})();
