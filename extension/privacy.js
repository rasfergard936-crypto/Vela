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

  root.velaIsSensitiveHost = velaIsSensitiveHost;
  root.velaIsSensitiveUrl = velaIsSensitiveUrl;
  if (typeof module !== 'undefined' && module.exports) {
    module.exports = { velaIsSensitiveHost, velaIsSensitiveUrl };
  }
})(typeof globalThis !== 'undefined' ? globalThis : self);
