export const END_SENTINEL = '===GEMINI_WEB_END===';

export function buildWrappedPrompt(prompt, { role = '', useSentinel = true } = {}) {
  const parts = [];
  if (role && role.trim()) {
    parts.push(`[子代理角色 / Role]: ${role.trim()}`);
  }
  parts.push(String(prompt || '').trim());
  if (useSentinel) {
    parts.push(`\n[输出约定] 请直接给出完整、结构化的回答，并在全部内容结束后的最后一行单独输出：${END_SENTINEL}`);
  }
  return parts.join('\n\n');
}

export function stripEndSentinel(text) {
  if (!text) return '';
  return String(text)
    .replace(/\r\n/g, '\n')
    .replace(/\n*={1,4}\s*GEMINI_WEB_END\s*={1,4}\s*$/i, '')
    .trim();
}

export function buildInspectPageScript() {
  return `(() => {
    const href = location.href;
    const title = document.title;

    function queryAllDeep(selector, root = document) {
      const results = [];
      const visited = new Set();
      function walk(node) {
        if (!node || visited.has(node)) return;
        visited.add(node);
        if (node.querySelectorAll) {
          try {
            for (const el of node.querySelectorAll(selector)) results.push(el);
          } catch {}
        }
        const children = node.querySelectorAll ? node.querySelectorAll('*') : [];
        for (const el of children) {
          if (el.shadowRoot) walk(el.shadowRoot);
        }
      }
      walk(root);
      return results;
    }

    function isVisible(el) {
      if (!el) return false;
      const rect = el.getBoundingClientRect();
      if (rect.width === 0 && rect.height === 0) return false;
      const style = window.getComputedStyle(el);
      return style.visibility !== 'hidden' && style.display !== 'none' && style.opacity !== '0';
    }

    const inputSelectors = [
      'rich-textarea .ql-editor[contenteditable="true"]',
      'div.ql-editor[contenteditable="true"]',
      'div[role="textbox"][contenteditable="true"]',
      'textarea[aria-label*="Gemini"]',
      'textarea[aria-label*="prompt"]',
      'textarea[aria-label*="输入"]'
    ];
    let editor = null;
    for (const sel of inputSelectors) {
      const found = queryAllDeep(sel).find(isVisible);
      if (found) { editor = found; break; }
    }

    const captchaSelectors = [
      'iframe[src*="recaptcha"]',
      'iframe[src*="hcaptcha"]',
      'iframe[src*="turnstile"]',
      '#captcha-form'
    ];
    const hasCaptcha = captchaSelectors.some(sel => queryAllDeep(sel).some(isVisible));

    const isAuthUrl = /accounts\\.google\\.com|consent\\.google\\.com|google\\.com\\/sorry/i.test(href);
    const signInLinks = queryAllDeep('a[href*="accounts.google.com"], button').filter(el => {
      if (!isVisible(el)) return false;
      const t = (el.innerText || el.getAttribute('aria-label') || '').trim();
      return /^(Sign in|登录|登入)$/i.test(t);
    });

    const needsLogin = isAuthUrl || (!editor && signInLinks.length > 0);

    const stopSelectors = [
      'button[aria-label*="Stop"]',
      'button[aria-label*="停止"]',
      'button.stop',
      '.stop-icon',
      'mat-icon[fonticon="stop"]'
    ];
    const stopBtn = stopSelectors.map(sel => queryAllDeep(sel).find(isVisible)).find(Boolean);
    const busyEl = queryAllDeep('model-response [aria-busy="true"], mat-progress-bar').find(isVisible);

    const responseNodes = queryAllDeep('model-response');
    const fallbackNodes = responseNodes.length ? responseNodes : queryAllDeep('[data-message-author-role="model"], message-content');

    return {
      href,
      title,
      readyState: document.readyState,
      isGeminiHost: /(^|\\.)gemini\\.google\\.com$/i.test(location.hostname),
      hasEditor: Boolean(editor),
      hasCaptcha,
      needsLogin,
      isGenerating: Boolean(stopBtn || busyEl),
      responseCount: fallbackNodes.length
    };
  })()`;
}

export function buildFocusAndClearEditorScript() {
  return `(() => {
    function queryAllDeep(selector, root = document) {
      const results = [];
      const visited = new Set();
      function walk(node) {
        if (!node || visited.has(node)) return;
        visited.add(node);
        if (node.querySelectorAll) {
          try {
            for (const el of node.querySelectorAll(selector)) results.push(el);
          } catch {}
        }
        const children = node.querySelectorAll ? node.querySelectorAll('*') : [];
        for (const el of children) {
          if (el.shadowRoot) walk(el.shadowRoot);
        }
      }
      walk(root);
      return results;
    }

    function isVisible(el) {
      if (!el) return false;
      const rect = el.getBoundingClientRect();
      if (rect.width === 0 && rect.height === 0) return false;
      const style = window.getComputedStyle(el);
      return style.visibility !== 'hidden' && style.display !== 'none';
    }

    const inputSelectors = [
      'rich-textarea .ql-editor[contenteditable="true"]',
      'div.ql-editor[contenteditable="true"]',
      'div[role="textbox"][contenteditable="true"]',
      'textarea[aria-label*="Gemini"]',
      'textarea[aria-label*="prompt"]',
      'textarea[aria-label*="输入"]'
    ];
    let editor = null;
    for (const sel of inputSelectors) {
      const found = queryAllDeep(sel).find(isVisible);
      if (found) { editor = found; break; }
    }
    if (!editor) return { ok: false, reason: 'Editor not found' };

    editor.scrollIntoView({ block: 'center' });
    editor.focus();
    editor.click();

    if (editor.tagName === 'TEXTAREA' || editor.tagName === 'INPUT') {
      editor.value = '';
      editor.dispatchEvent(new Event('input', { bubbles: true }));
    } else {
      const sel = window.getSelection();
      const range = document.createRange();
      range.selectNodeContents(editor);
      sel.removeAllRanges();
      sel.addRange(range);
      try {
        document.execCommand('delete', false);
      } catch {
        editor.textContent = '';
      }
      editor.dispatchEvent(new InputEvent('input', { bubbles: true, inputType: 'deleteContentBackward' }));
    }

    const rect = editor.getBoundingClientRect();
    return {
      ok: true,
      tag: editor.tagName,
      x: Math.round(rect.left + rect.width / 2),
      y: Math.round(rect.top + rect.height / 2)
    };
  })()`;
}

export function buildClickSendScript() {
  return `(() => {
    function queryAllDeep(selector, root = document) {
      const results = [];
      const visited = new Set();
      function walk(node) {
        if (!node || visited.has(node)) return;
        visited.add(node);
        if (node.querySelectorAll) {
          try {
            for (const el of node.querySelectorAll(selector)) results.push(el);
          } catch {}
        }
        const children = node.querySelectorAll ? node.querySelectorAll('*') : [];
        for (const el of children) {
          if (el.shadowRoot) walk(el.shadowRoot);
        }
      }
      walk(root);
      return results;
    }

    function isVisible(el) {
      if (!el) return false;
      const rect = el.getBoundingClientRect();
      if (rect.width === 0 && rect.height === 0) return false;
      const style = window.getComputedStyle(el);
      return style.visibility !== 'hidden' && style.display !== 'none';
    }

    const sendSelectors = [
      'button.send-button',
      'button[data-test-id="send-button"]',
      'button[aria-label*="Send message"]',
      'button[aria-label*="Send"]',
      'button[aria-label*="发送"]',
      'button[aria-label*="提交"]'
    ];
    for (const sel of sendSelectors) {
      const btn = queryAllDeep(sel).find(el => isVisible(el) && !el.disabled && el.getAttribute('aria-disabled') !== 'true');
      if (btn) {
        btn.click();
        return { clicked: true, selector: sel };
      }
    }
    return { clicked: false };
  })()`;
}

export function buildExtractResponsesScript(limit = 1) {
  return `(() => {
    const limit = ${Math.max(1, Math.min(20, Number(limit) || 1))};

    function queryAllDeep(selector, root = document) {
      const results = [];
      const visited = new Set();
      function walk(node) {
        if (!node || visited.has(node)) return;
        visited.add(node);
        if (node.querySelectorAll) {
          try {
            for (const el of node.querySelectorAll(selector)) results.push(el);
          } catch {}
        }
        const children = node.querySelectorAll ? node.querySelectorAll('*') : [];
        for (const el of children) {
          if (el.shadowRoot) walk(el.shadowRoot);
        }
      }
      walk(root);
      return results;
    }

    function isVisible(el) {
      if (!el) return false;
      const rect = el.getBoundingClientRect();
      if (rect.width === 0 && rect.height === 0) return false;
      const style = window.getComputedStyle(el);
      return style.visibility !== 'hidden' && style.display !== 'none';
    }

    function nodeToMarkdown(node, listDepth = 0) {
      if (!node) return '';
      if (node.nodeType === Node.TEXT_NODE) {
        return node.nodeValue || '';
      }
      if (node.nodeType !== Node.ELEMENT_NODE) return '';

      const tag = node.tagName.toLowerCase();
      if (['button', 'script', 'style', 'svg', 'mat-icon', 'noscript'].includes(tag)) return '';
      const cls = typeof node.className === 'string' ? node.className : '';
      if (/sr-only|visually-hidden|code-block-decoration|buttons-container|response-footer|thought-header/i.test(cls)) {
        return '';
      }
      if (node.getAttribute('aria-hidden') === 'true' && tag !== 'code' && tag !== 'pre') return '';

      if (tag === 'code-block' || cls.includes('code-block')) {
        const langEl = node.querySelector('.code-block-decoration span, .language, [data-test-id="code-language"]');
        const codeEl = node.querySelector('pre code, pre, code');
        let lang = (langEl?.textContent || '').trim().toLowerCase();
        if (!lang && codeEl?.className) {
          const m = String(codeEl.className).match(/language-([a-z0-9_+#-]+)/i);
          if (m) lang = m[1];
        }
        if (lang === 'code' || lang === 'plain text') lang = '';
        const raw = (codeEl?.innerText || codeEl?.textContent || '').replace(/\\n+$/, '');
        if (raw) return '\\n\\n\`\`\`' + lang + '\\n' + raw + '\\n\`\`\`\\n\\n';
      }

      if (tag === 'pre') {
        const codeEl = node.querySelector('code') || node;
        let lang = '';
        if (codeEl?.className) {
          const m = String(codeEl.className).match(/language-([a-z0-9_+#-]+)/i);
          if (m) lang = m[1];
        }
        const raw = (codeEl.innerText || codeEl.textContent || '').replace(/\\n+$/, '');
        return '\\n\\n\`\`\`' + lang + '\\n' + raw + '\\n\`\`\`\\n\\n';
      }

      if (tag === 'code') {
        const raw = node.textContent || '';
        return '\`' + raw.replace(/\`/g, '\\\\\`') + '\`';
      }

      if (tag === 'br') return '\\n';
      if (tag === 'hr') return '\\n\\n---\\n\\n';

      if (tag === 'table') {
        const rows = Array.from(node.querySelectorAll('tr')).map(tr =>
          Array.from(tr.querySelectorAll('th, td')).map(cell =>
            nodeToMarkdown(cell, listDepth).replace(/\\n+/g, ' ').replace(/\\|/g, '\\\\|').trim()
          )
        ).filter(r => r.length > 0);
        if (!rows.length) return '';
        const colCount = Math.max(...rows.map(r => r.length));
        const padRow = r => '| ' + Array.from({ length: colCount }, (_, i) => r[i] || '').join(' | ') + ' |';
        const header = padRow(rows[0]);
        const sep = '| ' + Array.from({ length: colCount }, () => '---').join(' | ') + ' |';
        const body = rows.slice(1).map(padRow).join('\\n');
        return '\\n\\n' + [header, sep, body].filter(Boolean).join('\\n') + '\\n\\n';
      }

      const childrenMd = () => {
        const root = node.shadowRoot || node;
        return Array.from(root.childNodes).map(ch => nodeToMarkdown(ch, listDepth)).join('');
      };

      if (/^h[1-6]$/.test(tag)) {
        const level = Number(tag[1]);
        const text = childrenMd().trim();
        return text ? '\\n\\n' + '#'.repeat(level) + ' ' + text + '\\n\\n' : '';
      }

      if (tag === 'p') {
        const text = childrenMd().trim();
        return text ? '\\n\\n' + text + '\\n\\n' : '';
      }

      if (tag === 'blockquote') {
        const text = childrenMd().trim();
        if (!text) return '';
        return '\\n\\n' + text.split('\\n').map(l => '> ' + l).join('\\n') + '\\n\\n';
      }

      if (tag === 'ul' || tag === 'ol') {
        const items = Array.from(node.children).filter(c => c.tagName && c.tagName.toLowerCase() === 'li');
        const lines = items.map((li, idx) => {
          const indent = '  '.repeat(listDepth);
          const prefix = tag === 'ol' ? (idx + 1) + '. ' : '- ';
          const body = Array.from(li.childNodes).map(ch => nodeToMarkdown(ch, listDepth + 1)).join('').trim();
          return indent + prefix + body.replace(/\\n\\n+/g, '\\n' + indent + '  ');
        });
        return '\\n' + lines.join('\\n') + '\\n';
      }

      if (tag === 'strong' || tag === 'b') {
        const text = childrenMd().trim();
        return text ? '**' + text + '**' : '';
      }

      if (tag === 'em' || tag === 'i') {
        const text = childrenMd().trim();
        return text ? '*' + text + '*' : '';
      }

      if (tag === 'a') {
        const text = childrenMd().trim();
        const href = node.getAttribute('href') || '';
        if (!text) return '';
        return href && !href.startsWith('javascript:') ? '[' + text + '](' + href + ')' : text;
      }

      return childrenMd();
    }

    function extractOne(container) {
      const contentEl =
        container.querySelector('message-content .markdown') ||
        container.querySelector('.model-response-text') ||
        container.querySelector('message-content') ||
        container;

      let md = nodeToMarkdown(contentEl)
        .replace(/[ \\t]+\\n/g, '\\n')
        .replace(/\\n{3,}/g, '\\n\\n')
        .trim();

      if (!md) {
        md = (contentEl.innerText || contentEl.textContent || '').trim();
      }

      const hasCopyBtn = Boolean(
        container.querySelector('copy-button, button[aria-label*="Copy"], button[aria-label*="复制"], button[data-test-id="copy-button"]')
      );

      return { text: md, hasCopyBtn };
    }

    const stopSelectors = [
      'button[aria-label*="Stop"]',
      'button[aria-label*="停止"]',
      'button.stop',
      '.stop-icon',
      'mat-icon[fonticon="stop"]'
    ];
    const isGenerating = Boolean(
      stopSelectors.some(sel => queryAllDeep(sel).some(isVisible)) ||
      queryAllDeep('model-response [aria-busy="true"], mat-progress-bar').some(isVisible)
    );

    let containers = queryAllDeep('model-response');
    if (!containers.length) {
      containers = queryAllDeep('[data-message-author-role="model"], message-content');
    }

    const total = containers.length;
    const slice = containers.slice(-limit).map(extractOne);

    return {
      href: location.href,
      title: document.title,
      totalResponses: total,
      isGenerating,
      responses: slice
    };
  })()`;
}
