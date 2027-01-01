package main

const enableWorldReset = false

const adminHTML = `<!doctype html>
<html lang="zh-Hant">
<head><meta charset="utf-8"><title>HOGAR 管理台</title>
<style>
body{font-family:system-ui,sans-serif;background:#111827;color:#f3f4f6;max-width:960px;margin:24px auto;padding:0 16px}
.card{background:#1f2937;border-radius:10px;padding:16px;margin-bottom:16px}
input,select,textarea,button{font:inherit;border-radius:6px;border:1px solid #374151;background:#111827;color:#f9fafb;padding:8px}
button{background:#2563eb;border:none;cursor:pointer;padding:8px 16px}
button:hover{background:#1d4ed8}
textarea{width:100%;height:200px;font-family:monospace;box-sizing:border-box}
pre{background:#0b1220;padding:12px;border-radius:8px;overflow:auto}
</style></head>
<body>
<h1>HOGAR 管理台</h1>
<div class="card" id="loginCard">
  <h3>管理員登入</h3>
  <input id="pw" type="password" placeholder="請輸入管理密碼" onkeydown="if(event.key==='Enter')login()">
  <button onclick="login()">登入</button>
  <span id="loginMsg"></span>
</div>
<div id="panel" style="display:none">
  <div class="card"><h3>服務狀態 <button onclick="loadAll()">重新整理</button> <button onclick="logout()">登出</button></h3><pre id="statusOut"></pre></div>
  <div class="card"><h3>伺服器 P2P (WebRTC) 開關</h3>
    <p>目前狀態：<b id="p2pState">載入中...</b></p>
    <button onclick="setP2P(true)">開啟伺服器 P2P</button>
    <button style="background:#dc2626" onclick="setP2P(false)">關閉伺服器 P2P（強制走 WS）</button>
    <span id="p2pMsg"></span>
  </div>
  <div class="card"><h3>叢集節點與動態資源切換</h3>
    <pre id="clusterOut">載入中...</pre>
    <button onclick="switchNode('secondary')">切換至從機 (secondary)</button>
    <button style="background:#059669" onclick="switchNode('primary')">切回主機 (primary)</button>
    <span id="switchMsg"></span>
  </div>
  <div class="card"><h3>設定編輯（world / services / bots / backends / client）</h3>
    <select id="cfgName" onchange="showCfg()"><option>world</option><option>services</option><option>bots</option><option>backends</option><option>client</option></select>
    <button onclick="saveCfg()">儲存</button> <span id="saveMsg"></span>
    <textarea id="cfgText"></textarea>
  </div>
</div>
<script>
let configs = {};
async function login(){
  const r = await fetch('/admin/api/login',{method:'POST',headers:{'Content-Type':'application/json'},body:JSON.stringify({password:document.getElementById('pw').value})});
  if(r.ok){document.getElementById('loginCard').style.display='none';document.getElementById('panel').style.display='block';loadAll();}
  else document.getElementById('loginMsg').textContent='密碼錯誤';
}
async function logout(){await fetch('/admin/api/logout',{method:'POST'});location.reload();}
async function loadAll(){
  const s = await fetch('/admin/api/status');
  if(!s.ok){document.getElementById('loginCard').style.display='block';document.getElementById('panel').style.display='none';return;}
  const st = await s.json();
  document.getElementById('statusOut').textContent = JSON.stringify(st,null,2);
  document.getElementById('p2pState').textContent = st.p2pEnabled ? '開啟 (ON)' : '關閉 (OFF)';
  document.getElementById('clusterOut').textContent = JSON.stringify({clusterMode: st.clusterMode, shardEpoch: st.shardEpoch, activeSimNode: st.activeSimNode, lastCheckpointBytes: st.lastCheckpointBytes, nodes: st.simNodes}, null, 2);
  configs = await (await fetch('/admin/api/config')).json();
  showCfg();
}
async function setP2P(enabled){
  const r = await fetch('/admin/api/p2p',{method:'POST',headers:{'Content-Type':'application/json'},body:JSON.stringify({enabled})});
  document.getElementById('p2pMsg').textContent = r.ok ? (enabled ? '已開啟' : '已關閉') : '切換失敗';
  if(r.ok) loadAll();
}
async function switchNode(target){
  document.getElementById('switchMsg').textContent = '切換中...';
  const r = await fetch('/admin/api/cluster/switch',{method:'POST',headers:{'Content-Type':'application/json'},body:JSON.stringify({target})});
  const j = await r.json().catch(()=>({}));
  document.getElementById('switchMsg').textContent = r.ok ? ('已切換至 ' + j.activeSimNode) : ('失敗：' + (j.error||r.status));
  loadAll();
}
function showCfg(){const k=document.getElementById('cfgName').value;document.getElementById('cfgText').value=JSON.stringify(configs[k]||{},null,2);}
async function saveCfg(){
  const k=document.getElementById('cfgName').value;
  const r = await fetch('/admin/api/config/'+k,{method:'PUT',headers:{'Content-Type':'application/json'},body:document.getElementById('cfgText').value});
  document.getElementById('saveMsg').textContent = r.ok ? '已儲存' : '儲存失敗';
  if(r.ok) loadAll();
}
loadAll();
</script></body></html>`

const statsHTML = `<!doctype html>
<html lang="zh-Hant"><head><meta charset="utf-8"><title>HOGAR 監測</title>
<style>body{font-family:system-ui,sans-serif;background:#111827;color:#f3f4f6;max-width:720px;margin:24px auto;padding:0 16px}pre{background:#1f2937;padding:16px;border-radius:10px}</style></head>
<body><h1>HOGAR 即時監測</h1><pre id="out">載入中...</pre>
<script>async function tick(){try{const r=await fetch('/stats');document.getElementById('out').textContent=JSON.stringify(await r.json(),null,2);}catch(e){}}tick();setInterval(tick,2000);</script></body></html>`
