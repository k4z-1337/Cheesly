/// Serves the clean public Cheesly download, release notes, live engine status, and legal page.
/// No public login or registration forms.
pub const PORTAL_HTML: &str = r##"<!doctype html>
<html lang="en">
<head>
  <meta charset="utf-8" />
  <meta name="viewport" content="width=device-width,initial-scale=1" />
  <title>Cheesly — Live Chess Analysis &amp; Auto-Updates</title>
  <style>
    :root { --bg:#0d1117; --card:#161b22; --card2:#1c232d; --border:#2b3544; --text:#e6edf3; --muted:#8b9bb0; --accent:#81b64c; --accent-hover:#93c85c; }
    * { box-sizing:border-box; }
    body { margin:0; font-family:system-ui,-apple-system,Segoe UI,Roboto,sans-serif; background:var(--bg); color:var(--text); line-height:1.5; }
    header { display:flex; justify-content:space-between; align-items:center; padding:16px 24px; border-bottom:1px solid var(--border); background:#11161d; }
    .brand { font-size:22px; font-weight:800; color:var(--accent); letter-spacing:.3px; }
    main { max-width:980px; margin:28px auto; padding:0 16px 56px; }
    .hero { background:linear-gradient(135deg,#161f16 0%,#161b22 65%); border:1px solid var(--border); border-radius:14px; padding:28px; margin-bottom:20px; }
    .hero h1 { margin:0 0 8px; font-size:28px; }
    .hero p { margin:0 0 18px; color:var(--muted); max-width:680px; }
    .dl-row { display:flex; flex-wrap:wrap; gap:12px; align-items:center; }
    .btn { display:inline-block; padding:12px 22px; border:0; border-radius:8px; background:var(--accent); color:#0b1106; font-weight:700; font-size:15px; text-decoration:none; cursor:pointer; }
    .btn:hover { background:var(--accent-hover); }
    .btn.secondary { background:#243140; color:var(--text); font-size:13px; padding:8px 13px; font-weight:600; }
    .btn.secondary:hover { background:#2e3e50; }
    .grid { display:grid; grid-template-columns:repeat(auto-fit,minmax(290px,1fr)); gap:16px; margin-bottom:20px; }
    .card { background:var(--card); border:1px solid var(--border); border-radius:12px; padding:20px; }
    h2,h3 { margin:0 0 10px; font-weight:650; }
    .badge { display:inline-block; padding:3px 10px; border-radius:999px; font-size:12px; font-weight:600; background:#233142; color:var(--text); }
    .badge.ok { background:#183a22; color:#6ee7b7; }
    .badge.warn { background:#422c12; color:#fbbf24; }
    .muted { color:var(--muted); font-size:13px; }
    .steps { margin:10px 0 0; padding-left:20px; color:var(--text); font-size:14px; }
    .steps li { margin-bottom:6px; }
    ul.changelog { margin:10px 0 0; padding-left:20px; font-size:14px; }
    ul.changelog li { margin-bottom:5px; }
    table { width:100%; border-collapse:collapse; font-size:13px; margin-top:8px; }
    th,td { text-align:left; padding:9px 8px; border-bottom:1px solid var(--border); vertical-align:top; }
    th { color:var(--muted); font-weight:600; }
    .tabs { display:flex; gap:8px; margin-bottom:12px; flex-wrap:wrap; }
    pre { background:#0b0f14; border:1px solid var(--border); padding:14px; border-radius:8px; overflow:auto; max-height:300px; font-size:12px; white-space:pre-wrap; margin:0; }
    code { background:#0b0f14; padding:2px 6px; border-radius:4px; font-size:12px; }
  </style>
</head>
<body>
<header>
  <div>
    <span class="brand">Cheesly</span>
    <span class="muted" style="margin-left:10px;">Lightweight Windows Chess HUD &amp; Remote Cheesly Engine</span>
  </div>
  <div id="topStatus"><span class="badge">Checking server...</span></div>
</header>
<main>
  <section class="hero">
    <h1 id="heroTitle">Cheesly for Windows</h1>
    <p>Detects your chessboard directly in any browser, streams live evaluations from the remote Cheesly Rust Engine server, and updates automatically with Ed25519 signature verification.</p>
    <div id="heroDownload" class="dl-row">
      <span class="muted">Checking latest signed Windows release...</span>
    </div>
    <div id="heroNotes" style="margin-top:16px;"></div>
  </section>

  <div class="grid">
    <div class="card">
      <h3>Quick Start</h3>
      <ol class="steps">
        <li>Download and extract the <code>Cheesly</code> zip archive anywhere on Windows.</li>
        <li>Launch <code>cheesly.exe</code> — no account or local engine install required.</li>
        <li>Open Chess.com in any browser, pick <strong>White</strong> or <strong>Black</strong>, and press <strong>START</strong>.</li>
        <li>Future updates download and verify automatically in the background.</li>
      </ol>
    </div>
    <div class="card">
      <h3>Remote Cheesly Engine Server</h3>
      <div id="healthBox" class="muted">Loading engine status...</div>
    </div>
  </div>

  <div class="card" style="margin-bottom:20px;">
    <h3>Release History</h3>
    <div id="releasesBox" class="muted">Loading releases...</div>
  </div>

  <div class="card">
    <h3>Legal, Privacy &amp; Permitted Use</h3>
    <div class="tabs">
      <button class="btn secondary" onclick="loadLegal('terms')">Terms of Service</button>
      <button class="btn secondary" onclick="loadLegal('privacy')">Privacy Policy</button>
      <button class="btn secondary" onclick="loadLegal('acceptable-use')">Acceptable &amp; Permitted Use</button>
      <button class="btn secondary" onclick="loadLegal('disclaimer')">Disclaimers</button>
    </div>
    <pre id="legalBox">Select a document above to review.</pre>
  </div>
</main>
<script>
async function api(path) {
  const res = await fetch(path);
  const text = await res.text();
  let data = null;
  try { data = JSON.parse(text); } catch { data = text; }
  if (!res.ok) throw new Error((data && data.message) || (data && data.error) || ('HTTP ' + res.status));
  return data;
}

function esc(s) {
  return String(s).replace(/[&<>"']/g, c => ({'&':'&amp;','<':'&lt;','>':'&gt;','"':'&quot;',"'":'&#39;'}[c]));
}

async function loadPublic() {
  try {
    const [h, e, s] = await Promise.all([api('/api/v1/health'), api('/api/v1/engine/info'), api('/api/v1/status')]);
    document.getElementById('topStatus').innerHTML =
      `<span class="badge ok">Server ${esc(h.status)} • ${e.configured_instances}x Cheesly Engine</span>`;
    document.getElementById('healthBox').innerHTML =
      `<div style="margin-bottom:6px;"><span class="badge ok">${esc(h.status)}</span> <span class="muted">Server v${esc(h.version)}</span></div>` +
      `<div><strong>Engine:</strong> ${esc(e.engine_name)}</div>` +
      `<div><strong>Pool:</strong> ${e.configured_instances} persistent remote workers × ${e.threads_per_instance} threads (${e.hash_mb_per_instance} MB hash each)</div>` +
      `<div><strong>CPU:</strong> ${esc(e.hardware.cpu_brand)} (${e.hardware.physical_cores}C/${e.hardware.logical_threads}T)</div>` +
      `<div class="muted" style="margin-top:8px;">Active clients: ${s.active_ws_clients} | Completed analyses: ${s.completed_analyses} | Cache hits: ${s.cache_hits}</div>`;
  } catch (err) {
    document.getElementById('topStatus').innerHTML = `<span class="badge warn">Offline</span>`;
    document.getElementById('healthBox').textContent = 'Unavailable: ' + err.message;
  }

  try {
    const rel = await api('/api/v1/updates/latest?channel=stable&platform=windows-x86_64');
    const m = rel.manifest;
    const sizeMb = (m.size_bytes / (1024 * 1024)).toFixed(2);
    const dlUrl = `/api/v1/updates/download/${encodeURIComponent(m.version)}/${encodeURIComponent(m.platform)}`;
    document.getElementById('heroTitle').textContent = `Cheesly v${m.version} for Windows`;
    document.getElementById('heroDownload').innerHTML =
      `<a class="btn" href="${dlUrl}">Download Cheesly v${esc(m.version)} (.zip • ${sizeMb} MB)</a>` +
      `<span class="badge ok">Ed25519 Signed (${esc(rel.key_id)})</span>` +
      `<span class="muted">SHA-256: <code>${esc(m.sha256.slice(0, 16))}...</code></span>`;
    if (Array.isArray(m.changelog) && m.changelog.length) {
      document.getElementById('heroNotes').innerHTML =
        `<div class="muted"><strong>What's new in v${esc(m.version)}:</strong></div>` +
        `<ul class="changelog">${m.changelog.map(line => `<li>${esc(line)}</li>`).join('')}</ul>`;
    }
  } catch {
    document.getElementById('heroDownload').innerHTML =
      `<span class="muted">No stable Windows release published yet.</span>`;
  }

  try {
    const resp = await api('/api/v1/updates/releases');
    const list = Array.isArray(resp) ? resp : (resp && Array.isArray(resp.releases) ? resp.releases : []);
    if (!list.length) {
      document.getElementById('releasesBox').textContent = 'No releases published yet.';
      return;
    }
    const rows = list.slice(0, 10).map(r => {
      const dl = `/api/v1/updates/download/${encodeURIComponent(r.version)}/${encodeURIComponent(r.platform)}`;
      const dt = (r.published_at || '').slice(0, 10);
      const notes = Array.isArray(r.changelog) ? r.changelog.map(esc).join('<br>') : '';
      return `<tr>` +
        `<td><strong>v${esc(r.version)}</strong><br><span class="muted">${esc(r.channel)} • ${esc(dt)}</span></td>` +
        `<td>${notes || '<span class="muted">—</span>'}</td>` +
        `<td><a class="btn secondary" href="${dl}">Download</a></td>` +
      `</tr>`;
    }).join('');
    document.getElementById('releasesBox').innerHTML =
      `<table><tr><th>Version</th><th>Notes</th><th>Package</th></tr>${rows}</table>`;
  } catch (err) {
    document.getElementById('releasesBox').textContent = 'Could not load release history: ' + err.message;
  }
}

async function loadLegal(doc) {
  try {
    const res = await api('/api/v1/legal/' + doc);
    document.getElementById('legalBox').textContent = res.content_markdown;
  } catch (err) {
    document.getElementById('legalBox').textContent = 'Failed to load document: ' + err.message;
  }
}

loadPublic();
</script>
</body>
</html>
"##;

/// Serves the isolated Administrator Management Console at `/admin` (strictly RBAC-protected,
/// no public self-registration, no hardcoded credentials or demo buttons).
pub const ADMIN_PORTAL_HTML: &str = r##"<!doctype html>
<html lang="en">
<head>
  <meta charset="utf-8" />
  <meta name="viewport" content="width=device-width,initial-scale=1" />
  <title>Cheesly — Admin Console</title>
  <style>
    :root { --bg:#0f1419; --card:#171f27; --border:#26323f; --text:#e6edf3; --muted:#8b9bb0; --accent:#81b64c; --danger:#ef4444; }
    * { box-sizing:border-box; }
    body { margin:0; font-family:system-ui,-apple-system,Segoe UI,Roboto,sans-serif; background:var(--bg); color:var(--text); }
    header { display:flex; justify-content:space-between; align-items:center; padding:16px 24px; border-bottom:1px solid var(--border); background:#121820; }
    .brand { font-size:20px; font-weight:700; color:var(--accent); text-decoration:none; }
    main { max-width:1100px; margin:24px auto; padding:0 16px 48px; }
    .grid { display:grid; grid-template-columns:repeat(auto-fit,minmax(300px,1fr)); gap:16px; margin-bottom:20px; }
    .card { background:var(--card); border:1px solid var(--border); border-radius:10px; padding:18px; }
    h2,h3,h4 { margin-top:0; font-weight:600; }
    label { display:block; font-size:13px; color:var(--muted); margin:10px 0 4px; }
    input { width:100%; padding:9px 11px; border-radius:6px; border:1px solid var(--border); background:#0d1217; color:var(--text); }
    button { margin-top:12px; padding:9px 14px; border:0; border-radius:6px; background:var(--accent); color:#0b1106; font-weight:600; cursor:pointer; }
    button.secondary { background:#243140; color:var(--text); }
    button.danger { background:var(--danger); color:#fff; }
    table { width:100%; border-collapse:collapse; font-size:13px; margin-top:8px; }
    th,td { text-align:left; padding:8px; border-bottom:1px solid var(--border); }
    .muted { color:var(--muted); font-size:13px; }
    .hidden { display:none; }
    .msg { padding:10px 12px; border-radius:6px; margin:10px 0; font-size:13px; background:#1c2a3a; }
    .msg.err { background:#3b181d; color:#fecaca; }
  </style>
</head>
<body>
<header>
  <div><a class="brand" href="/">Cheesly</a> <span class="muted" style="margin-left:8px;">Administrator Console</span></div>
  <div id="userBar" class="muted">Admin sign-in required</div>
</header>
<main>
  <div id="authSection" class="card" style="max-width:420px;margin:32px auto;">
    <h3>Administrator Sign In</h3>
    <label>Admin Email</label>
    <input id="loginEmail" type="email" autocomplete="username" placeholder="admin@domain.com" />
    <label>Password</label>
    <input id="loginPassword" type="password" autocomplete="current-password" placeholder="Enter admin password" />
    <button onclick="doLogin()">Sign In</button>
    <div id="loginMsg"></div>
  </div>

  <div id="adminSection" class="hidden">
    <div style="display:flex;justify-content:space-between;align-items:center;margin-bottom:16px;">
      <h2 style="margin:0;">Server &amp; Account Administration</h2>
      <div>
        <button class="secondary" style="margin-top:0;" onclick="recycleEngine()">Recycle Engine Workers</button>
        <button class="danger" style="margin-top:0;" onclick="logout()">Sign Out</button>
      </div>
    </div>
    <div class="grid">
      <div class="card">
        <h3>Users &amp; Approvals</h3>
        <div id="adminUsersBox" class="muted">Loading...</div>
      </div>
      <div class="card">
        <h3>Invite Codes</h3>
        <label>Max Uses</label>
        <input id="invMaxUses" type="number" value="5" min="1" />
        <button onclick="createInvite()">Generate Invite Code</button>
        <div id="adminInvitesBox" class="muted" style="margin-top:10px;">Loading...</div>
      </div>
    </div>
    <div class="grid">
      <div class="card">
        <h3>Create Invoice</h3>
        <label>User ID</label>
        <input id="invUserId" type="text" placeholder="UUID of user" />
        <label>Amount (cents, e.g. 999 for $9.99)</label>
        <input id="invAmount" type="number" value="999" min="0" />
        <label>Description</label>
        <input id="invDesc" type="text" value="Cheesly Pro Monthly Subscription" />
        <button onclick="createInvoice()">Issue Invoice</button>
        <div id="invCreateMsg"></div>
      </div>
      <div class="card">
        <h3>Recent Audit Logs</h3>
        <div id="adminAuditBox" class="muted">Loading...</div>
      </div>
    </div>
  </div>
</main>
<script>
let token = sessionStorage.getItem('cheesly_admin_jwt') || '';

async function api(path, opts = {}) {
  const headers = Object.assign({ 'Content-Type': 'application/json' }, opts.headers || {});
  if (token) headers['Authorization'] = 'Bearer ' + token;
  const res = await fetch(path, Object.assign({}, opts, { headers }));
  const text = await res.text();
  let data = null;
  try { data = JSON.parse(text); } catch { data = text; }
  if (!res.ok) throw new Error((data && data.message) || (data && data.error) || ('HTTP ' + res.status));
  return data;
}

async function doLogin() {
  const box = document.getElementById('loginMsg');
  box.innerHTML = '';
  try {
    const res = await api('/api/v1/auth/login', {
      method: 'POST',
      body: JSON.stringify({
        email: document.getElementById('loginEmail').value.trim(),
        password: document.getElementById('loginPassword').value
      })
    });
    if (!res.user || res.user.role !== 'admin') {
      throw new Error('Administrator role required');
    }
    token = res.access_token;
    sessionStorage.setItem('cheesly_admin_jwt', token);
    document.getElementById('loginPassword').value = '';
    await loadAdmin();
  } catch (e) {
    box.innerHTML = `<div class="msg err">${e.message}</div>`;
  }
}

async function loadAdmin() {
  if (!token) return;
  try {
    const me = await api('/api/v1/me');
    if (me.role !== 'admin') { logout(); return; }
    document.getElementById('authSection').classList.add('hidden');
    document.getElementById('adminSection').classList.remove('hidden');
    document.getElementById('userBar').textContent = `${me.email} (admin)`;
    const [users, invites, audits] = await Promise.all([
      api('/api/v1/admin/users'),
      api('/api/v1/admin/invites'),
      api('/api/v1/admin/audit-logs')
    ]);
    document.getElementById('adminUsersBox').innerHTML =
      '<table><tr><th>Email</th><th>Role</th><th>Status</th><th>Action</th></tr>' +
      users.map(u => `<tr><td>${u.email}<br><span class="muted">${u.id}</span></td><td>${u.role}</td><td>${u.status}</td><td>` +
        `<button class="secondary" style="margin:2px;padding:4px 8px;" onclick="setUserStatus('${u.id}','active')">Approve</button>` +
        `<button class="danger" style="margin:2px;padding:4px 8px;" onclick="setUserStatus('${u.id}','suspended')">Suspend</button></td></tr>`).join('') + '</table>';
    document.getElementById('adminInvitesBox').innerHTML =
      '<table><tr><th>Code</th><th>Uses</th><th>Active</th></tr>' +
      invites.map(i => `<tr><td><code>${i.code}</code></td><td>${i.uses}/${i.max_uses}</td><td>${i.active}</td></tr>`).join('') + '</table>';
    document.getElementById('adminAuditBox').innerHTML =
      '<table><tr><th>Action</th><th>Resource</th><th>IP</th></tr>' +
      audits.slice(0, 15).map(a => `<tr><td>${a.action}</td><td>${a.resource}</td><td>${a.ip_address || '-'}</td></tr>`).join('') + '</table>';
  } catch {
    logout();
  }
}

async function setUserStatus(id, status) {
  await api(`/api/v1/admin/users/${id}/status`, { method: 'POST', body: JSON.stringify({ status }) });
  loadAdmin();
}
async function createInvite() {
  const max_uses = parseInt(document.getElementById('invMaxUses').value, 10) || 1;
  await api('/api/v1/admin/invites', { method: 'POST', body: JSON.stringify({ max_uses }) });
  loadAdmin();
}
async function createInvoice() {
  const box = document.getElementById('invCreateMsg');
  try {
    await api('/api/v1/admin/invoices', {
      method: 'POST',
      body: JSON.stringify({
        user_id: document.getElementById('invUserId').value.trim(),
        amount_cents: parseInt(document.getElementById('invAmount').value, 10) || 0,
        currency: 'USD',
        description: document.getElementById('invDesc').value.trim()
      })
    });
    box.innerHTML = '<div class="msg">Invoice issued.</div>';
  } catch (e) { box.innerHTML = `<div class="msg err">${e.message}</div>`; }
}
async function recycleEngine() {
  await api('/api/v1/admin/engine/recycle', { method: 'POST', body: '{}' });
  loadAdmin();
}
function logout() {
  token = '';
  sessionStorage.removeItem('cheesly_admin_jwt');
  document.getElementById('authSection').classList.remove('hidden');
  document.getElementById('adminSection').classList.add('hidden');
  document.getElementById('userBar').textContent = 'Admin sign-in required';
}
if (token) loadAdmin();
</script>
</body>
</html>
"##;
