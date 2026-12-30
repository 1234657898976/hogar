/**
 * 前端伺服器選單初始化
 * 從後端 /serverlist 取得伺服器列表，填入下拉選單
 * 使用 localStorage 記住上次選的伺服器（依地址比對，不受列表順序影響）
 */
window.SERVERS_READY = new Promise(function (resolve) {
    window.addEventListener('DOMContentLoaded', function () {
        var select = document.getElementById('gamemode');
        if (!select) { resolve(); return; }

        var savedAddr = null;
        try { savedAddr = localStorage.getItem('lastServerAddr'); } catch (e) {}

        fetch('/serverlist')
            .then(function (r) { return r.json(); })
            .then(function (servers) {
                if (!servers || !servers.length) {
                    select.innerHTML = '<option disabled>無可用伺服器</option>';
                    resolve();
                    return;
                }
                window.GAME_SERVERS = servers;
                var html = '';
                for (var i = 0; i < servers.length; i++) {
                    var s = servers[i];
                    var addr = s.address || s.endpoint || '';
                    var sel = (savedAddr && addr === savedAddr) ? ' selected' : (i === 0 && !savedAddr ? ' selected' : '');
                    html += '<option value="' + addr + '"' + sel + '>' + s.name + '</option>';
                }
                select.innerHTML = html;
                resolve();
            })
            .catch(function () {
                select.innerHTML = '<option disabled>載入伺服器失敗</option>';
                resolve();
            });

        select.addEventListener('change', function () {
            try { localStorage.setItem('lastServerAddr', select.value); } catch (e) {}
        });
    });
});

// 由 address 查 engine；查不到回傳 'ogar'（預設）
window.getServerEngine = function (address) {
    if (!address) return 'ogar';
    var list = window.GAME_SERVERS;
    if (list && list.length) {
        for (var i = 0; i < list.length; i++) {
            if ((list[i].address || list[i].endpoint) === address) return list[i].engine || 'ogar';
        }
    }
    return 'ogar';
};
