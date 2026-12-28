'use strict';

(function (root) {
  const EXACT_HOSTS = new Set([
    'accounts.google.com', 'mail.google.com', 'myaccount.google.com',
    'pay.google.com', 'wallet.google.com', 'login.microsoftonline.com',
    'login.live.com', 'account.live.com', 'appleid.apple.com', 'icloud.com',
    'proton.me', 'protonmail.com', 'tutanota.com', 'turkiye.gov.tr',
    'paypal.com', 'stripe.com', 'iyzico.com', 'paytr.com', 'papara.com',
    'wise.com', 'revolut.com', 'klarna.com', 'adyen.com', '1password.com',
    'bitwarden.com', 'lastpass.com', 'dashlane.com', 'garantibbva.com.tr',
    'yapikredi.com.tr', 'akbank.com', 'isbank.com.tr', 'ziraatbank.com.tr',
    'vakifbank.com.tr', 'halkbank.com.tr', 'denizbank.com', 'qnbfinansbank.com',
    'enpara.com', 'teb.com.tr', 'kuveytturk.com.tr', 'albaraka.com.tr',
    'bkm.com.tr', 'chase.com', 'wellsfargo.com', 'bankofamerica.com',
    'citibank.com', 'hsbc.com', 'barclays.co.uk', 'auth0.com', 'okta.com',
    'duosecurity.com'
  ]);
  const FIRST_LABELS = new Set([
    'login', 'signin', 'sign-in', 'auth', 'oauth', 'sso', 'account',
    'accounts', 'mail', 'webmail', 'outlook', 'banking', 'ebanking',
    'internetbanking', 'checkout', 'pay', 'payment', 'payments', 'billing',
    'wallet', 'identity'
  ]);
  const BENIGN_BANK_LABELS = new Set([
    'softbank', 'soundbank', 'foodbank', 'riverbank', 'databank',
    'powerbank', 'bloodbank', 'seedbank', 'wordbank', 'codebank'
  ]);

  function velaIsSensitiveHost(host) {
    const h = String(host || '').trim().replace(/\.+$/, '').toLowerCase();
    if (!h) return true;
    for (const d of EXACT_HOSTS) {
      if (h === d || h.endsWith('.' + d)) return true;
    }
    if (/\.(gov|gov\.tr|gov\.uk|mil|bel\.tr|pol\.tr)$/.test(h)) return true;
    const parts = h.split('.');
    if (
      parts.some((p) => p.includes('bank') && !BENIGN_BANK_LABELS.has(p)) ||
      h.includes('webmail') ||
      h.includes('e-devlet')
    ) return true;
    if (FIRST_LABELS.has(parts[0])) return true;
    return parts.some((p) => p === 'outlook' || p === 'auth0' || p === 'okta');
  }

  function velaIsSensitiveUrl(rawUrl) {
    try {
      const u = new URL(String(rawUrl || '').trim());
      if (u.protocol === 'blob:') {
        const inner = new URL(u.pathname);
        return (inner.protocol !== 'http:' && inner.protocol !== 'https:') || velaIsSensitiveHost(inner.hostname);
      }
      if (u.protocol !== 'http:' && u.protocol !== 'https:') return true;
      return velaIsSensitiveHost(u.hostname);
    } catch {
      return true;
    }
  }

  function velaIsPrivateHost(host) {
    const h = String(host || '').trim().replace(/\.+$/, '').replace(/^\[|\]$/g, '').toLowerCase();
    if (!h) return true;
    if (h === 'localhost' || h.endsWith('.localhost') || h === 'metadata.google.internal' || h.endsWith('.internal')) return true;
    if (h === '::1' || h === '::' || /^fe[89ab][0-9a-f]:/.test(h) || /^f[cd][0-9a-f]{2}:/.test(h)) return true;
    const mapped = h.match(/^::ffff:(\d+\.\d+\.\d+\.\d+)$/);
    const v4 = (mapped ? mapped[1] : h).match(/^(\d{1,3})\.(\d{1,3})\.(\d{1,3})\.(\d{1,3})$/);
    if (v4) {
      const a = Number(v4[1]), b = Number(v4[2]);
      if (a === 0 || a === 10 || a === 127) return true;
      if (a === 169 && b === 254) return true;
      if (a === 172 && b >= 16 && b <= 31) return true;
      if (a === 192 && b === 168) return true;
      if (a === 100 && b >= 64 && b <= 127) return true;
      if (a === 198 && (b === 18 || b === 19)) return true;
      if (a >= 224) return true;
    }
    return false;
  }

  function velaIsPrivateUrl(rawUrl) {
    try {
      const u = new URL(String(rawUrl || '').trim());
      if (u.protocol === 'blob:') {
        const inner = new URL(u.pathname);
        return (inner.protocol !== 'http:' && inner.protocol !== 'https:') || velaIsPrivateHost(inner.hostname);
      }
      if (u.protocol !== 'http:' && u.protocol !== 'https:') return true;
      return velaIsPrivateHost(u.hostname);
    } catch {
      return true;
    }
  }

  root.velaIsSensitiveHost = velaIsSensitiveHost;
  root.velaIsSensitiveUrl = velaIsSensitiveUrl;
  root.velaIsPrivateHost = velaIsPrivateHost;
  root.velaIsPrivateUrl = velaIsPrivateUrl;
  if (typeof module !== 'undefined' && module.exports) {
    module.exports = { velaIsSensitiveHost, velaIsSensitiveUrl, velaIsPrivateHost, velaIsPrivateUrl };
  }
})(typeof globalThis !== 'undefined' ? globalThis : self);
