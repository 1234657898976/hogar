package main

import (
	"bytes"
	"encoding/json"
	"flag"
	"fmt"
	"html"
	"log"
	"net"
	"net/http"
	"net/url"
	"os"
	"path/filepath"
	"strings"
	"sync"
	"sync/atomic"
	"time"
)

type ServicesConfig struct {
	SimIntlinkListen      string   `json:"simIntlinkListen"`
	SimSecondaryIntlink   string   `json:"simSecondaryIntlink,omitempty"`
	ClusterMode           string   `json:"clusterMode,omitempty"`
	SimShards             []string `json:"simShards,omitempty"`
	ShardRebalanceSec     int      `json:"shardRebalanceSec,omitempty"`
	ShardMargin           float64  `json:"shardMargin,omitempty"`
	AutoFailover          bool     `json:"autoFailover,omitempty"`
	GatewayListen         string   `json:"gatewayListen"`
	AdminListen           string   `json:"adminListen"`
	CheckpointTicks       int      `json:"checkpointTicks"`
	MaxConnectionsPerIP   int      `json:"maxConnectionsPerIp"`
	RateLimitFramesPerSec int      `json:"rateLimitFramesPerSec"`
	TrustProxyHeaders     bool     `json:"trustProxyHeaders,omitempty"`
	P2PEnabled            *bool    `json:"p2pEnabled,omitempty"`
	P2PStunURLs           []string `json:"p2pStunUrls,omitempty"`
}

type SecretsConfig struct {
	AdminPassword string `json:"adminPassword"`
	ClusterToken  string `json:"clusterToken"`
}

type BackendEntry struct {
	Name        string `json:"name"`
	Address     string `json:"address,omitempty"`
	Endpoint    string `json:"endpoint"`
	Engine      string `json:"engine"`
	StatsPort   int    `json:"statsPort"`
	ProxyTarget string `json:"proxyTarget,omitempty"`
	ProxyTLS    bool   `json:"proxyTls,omitempty"`
}

type ClientConfig struct {
	Mode3DefaultZoom     float64  `json:"mode3DefaultZoom"`
	Mode3MinZoom         float64  `json:"mode3MinZoom"`
	Mode3MaxZoom         float64  `json:"mode3MaxZoom"`
	Mode3ZoomSensitivity float64  `json:"mode3ZoomSensitivity"`
	NetMagic             string   `json:"netMagic"`
	Debug                bool     `json:"debug"`
	P2PEnabled           bool     `json:"p2pEnabled"`
	P2PStunURLs          []string `json:"p2pStunUrls,omitempty"`
}

type GatewayStats struct {
	activeConns    atomic.Int64
	p2pActiveConns atomic.Int64
	framesIn       atomic.Uint64
	framesOut      atomic.Uint64
	bytesIn        atomic.Uint64
	bytesOut       atomic.Uint64
	rateLimited    atomic.Uint64
	ipBlocked      atomic.Uint64
	startedAt      time.Time
}

type IPConnTracker struct {
	mu     sync.Mutex
	counts map[string]int
	limit  int
}

func NewIPConnTracker(limit int) *IPConnTracker {
	if limit <= 0 {
		limit = 16
	}
	return &IPConnTracker{counts: make(map[string]int), limit: limit}
}

func (t *IPConnTracker) Acquire(ip string) bool {
	t.mu.Lock()
	defer t.mu.Unlock()
	if t.counts[ip] >= t.limit {
		return false
	}
	t.counts[ip]++
	return true
}

func (t *IPConnTracker) Release(ip string) {
	t.mu.Lock()
	defer t.mu.Unlock()
	if t.counts[ip] <= 1 {
		delete(t.counts, ip)
	} else {
		t.counts[ip]--
	}
}

func loadJSON[T any](path string, dst *T) error {
	raw, err := os.ReadFile(path)
	if err != nil {
		return err
	}
	raw = bytes.TrimPrefix(raw, []byte{0xEF, 0xBB, 0xBF})
	return json.Unmarshal(raw, dst)
}

func readSkinsList(webDir string) []string {
	skinsDir := filepath.Join(webDir, "skins")
	if raw, err := os.ReadFile(filepath.Join(skinsDir, "manifest.json")); err == nil {
		var m struct {
			Skins []string `json:"skins"`
		}
		if json.Unmarshal(raw, &m) == nil && len(m.Skins) > 0 {
			return m.Skins
		}
	}
	entries, err := os.ReadDir(skinsDir)
	if err != nil {
		return []string{}
	}
	out := make([]string, 0, len(entries))
	for _, e := range entries {
		if !e.IsDir() && strings.HasSuffix(strings.ToLower(e.Name()), ".png") {
			out = append(out, strings.TrimSuffix(e.Name(), filepath.Ext(e.Name())))
		}
	}
	return out
}

func safeTarget(raw string) string {
	if raw == "" {
		return "skinA"
	}
	for _, ch := range raw {
		if !((ch >= 'a' && ch <= 'z') || (ch >= 'A' && ch <= 'Z') || (ch >= '0' && ch <= '9') || ch == '_' || ch == '-') {
			return "skinA"
		}
	}
	return raw
}

func buildMux(dataDir, webDir string, svc ServicesConfig, router *SimRouter, p2p *P2PManager, auth *AdminAuth, st *GatewayStats, tracker *IPConnTracker, moeTarget string) *http.ServeMux {
	mux := http.NewServeMux()

	statsSnapshot := func() map[string]any {
		return map[string]any{
			"simConnected":        router.IsConnected(),
			"clusterMode":         router.ClusterMode(),
			"shardEpoch":          router.ShardEpoch(),
			"activeSimNode":       router.ActiveKey(),
			"simNodes":            router.NodeStatuses(),
			"lastCheckpointBytes": router.LastCheckpointBytes(),
			"lastSwitchAt":        router.LastSwitchAt(),
			"p2pEnabled":          p2p != nil && p2p.IsEnabled(),
			"p2pActiveConns":      st.p2pActiveConns.Load(),
			"wsActiveConns":       st.activeConns.Load(),
			"activeConns":         st.activeConns.Load() + st.p2pActiveConns.Load(),
			"framesIn":            st.framesIn.Load(),
			"framesOut":           st.framesOut.Load(),
			"bytesIn":             st.bytesIn.Load(),
			"bytesOut":            st.bytesOut.Load(),
			"rateLimited":         st.rateLimited.Load(),
			"ipBlocked":           st.ipBlocked.Load(),
			"uptimeSec":           int64(time.Since(st.startedAt).Seconds()),
		}
	}

	mux.HandleFunc("/stats", func(w http.ResponseWriter, r *http.Request) {
		w.Header().Set("Content-Type", "application/json")
		_ = json.NewEncoder(w).Encode(statsSnapshot())
	})

	mux.HandleFunc("/serverlist", func(w http.ResponseWriter, r *http.Request) {
		var list []BackendEntry
		if err := loadJSON(filepath.Join(dataDir, "backends.json"), &list); err != nil {
			http.Error(w, "cannot read backends", http.StatusInternalServerError)
			return
		}
		for i := range list {
			if list[i].Address == "" {
				list[i].Address = list[i].Endpoint
			}
		}
		if moeTarget != "" {
			list = append(list, BackendEntry{
				Name:     "MOE 本機對照",
				Address:  "/ws-moe",
				Endpoint: "/ws-moe",
				Engine:   "ogar",
			})
		}
		w.Header().Set("Content-Type", "application/json")
		_ = json.NewEncoder(w).Encode(list)
	})

	mux.HandleFunc("/clientconfig", func(w http.ResponseWriter, r *http.Request) {
		var cc ClientConfig
		if err := loadJSON(filepath.Join(dataDir, "client.json"), &cc); err != nil {
			cc = ClientConfig{
				Mode3DefaultZoom:     0.3,
				Mode3MinZoom:         0.00001,
				Mode3MaxZoom:         5.0,
				Mode3ZoomSensitivity: 0.98,
				NetMagic:             "5AF3C0DE",
				Debug:                false,
			}
		}
		if p2p != nil {
			cc.P2PEnabled = p2p.IsEnabled()
			cc.P2PStunURLs = p2p.StunURLs()
		}
		w.Header().Set("Content-Type", "application/json")
		w.Header().Set("Cache-Control", "no-store")
		_ = json.NewEncoder(w).Encode(cc)
	})

	mux.HandleFunc("/map/", func(w http.ResponseWriter, r *http.Request) {
		raw, err := os.ReadFile(filepath.Join(dataDir, "world.json"))
		if err != nil {
			http.Error(w, "map not found", http.StatusNotFound)
			return
		}
		w.Header().Set("Content-Type", "application/json")
		_, _ = w.Write(raw)
	})

	mux.HandleFunc("/checkdir.php", func(w http.ResponseWriter, r *http.Request) {
		skins := readSkinsList(webDir)
		sb, _ := json.Marshal(skins)
		w.Header().Set("Content-Type", "application/json")
		_ = json.NewEncoder(w).Encode(map[string]string{"names": string(sb)})
	})

	mux.HandleFunc("/include/gallery.php", func(w http.ResponseWriter, r *http.Request) {
		target := safeTarget(r.URL.Query().Get("target"))
		skins := readSkinsList(webDir)
		var b strings.Builder
		b.WriteString("<link href=\"assets/css/gallery.css\" rel=\"stylesheet\">\n<div class=\"row center\">\n<ul>\n")
		for _, name := range skins {
			safeName := html.EscapeString(name)
			bgName := url.PathEscape(name)
			fmt.Fprintf(&b, "<li class=\"skin\" onclick=\"$('#%s').val($(this).find('.title').text()); if(typeof updateSkinPreviewById==='function') updateSkinPreviewById('%s');\" data-dismiss=\"modal\">\n", target, target)
			fmt.Fprintf(&b, "<div class=\"circular\" style='background-image: url(\"./skins/%s.png\")'></div>\n", bgName)
			fmt.Fprintf(&b, "<h4 class=\"title\">%s</h4>\n</li>\n", safeName)
		}
		b.WriteString("</ul>\n</div>")
		w.Header().Set("Content-Type", "text/html; charset=utf-8")
		_, _ = w.Write([]byte(b.String()))
	})

	mux.HandleFunc("/skin-fetch", makeSkinFetchHandler(svc.TrustProxyHeaders))

	// Register AGAR2 WebRTC P2P offer endpoint (signals over HTTPS/CF Tunnel, punches UDP direct)
	rateLimit := svc.RateLimitFramesPerSec
	if rateLimit <= 0 {
		rateLimit = 120
	}
	if p2p != nil {
		mux.HandleFunc("/rtc-offer", p2p.MakeOfferHandler(router, st, tracker, svc.TrustProxyHeaders, rateLimit))
	}

	// Register AGAR2 WebSocket endpoint -> INTLINK -> Rust sim
	mux.HandleFunc("/ws", func(w http.ResponseWriter, r *http.Request) {
		ip := requestClientIP(r, svc.TrustProxyHeaders)
		if !tracker.Acquire(ip) {
			st.ipBlocked.Add(1)
			http.Error(w, "too many connections from ip", http.StatusTooManyRequests)
			return
		}
		defer tracker.Release(ip)

		ws, err := upgradeWS(w, r)
		if err != nil {
			return
		}
		defer ws.Close()

		type wsOutMsg struct {
			msgType byte
			payload []byte
		}
		outCh := make(chan wsOutMsg, 64)
		wsDone := make(chan struct{})
		writerDone := make(chan struct{})
		go func() {
			defer close(writerDone)
			for {
				select {
				case m := <-outCh:
					switch m.msgType {
					case msgData:
						st.framesOut.Add(1)
						st.bytesOut.Add(uint64(len(m.payload)))
						_ = ws.WriteFrame(0x02, m.payload)
					case msgClose:
						if len(m.payload) > 0 && m.payload[0] == closeReasonMigrating {
							ws.CloseWithCode(4010, "migrating")
						} else if len(m.payload) > 0 && m.payload[0] == 3 {
							ws.CloseWithCode(4001, "handshake rejected")
						} else {
							ws.CloseWithCode(4004, "sim closed")
						}
						return
					}
				case <-wsDone:
					return
				}
			}
		}()

		rc, err := router.RegisterConn(func(msgType byte, payload []byte) {
			if msgType == msgClose {
				select {
				case outCh <- wsOutMsg{msgType: msgClose, payload: payload}:
				default:
					select {
					case <-outCh:
					default:
					}
					select {
					case outCh <- wsOutMsg{msgType: msgClose, payload: payload}:
					default:
					}
				}
				return
			}
			select {
			case outCh <- wsOutMsg{msgType: msgType, payload: payload}:
			default:
			}
		})
		if err != nil {
			close(wsDone)
			<-writerDone
			ws.CloseWithCode(4004, "sim offline")
			return
		}
		defer func() {
			close(wsDone)
			rc.Close(0)
			<-writerDone
		}()

		st.activeConns.Add(1)
		defer st.activeConns.Add(-1)

		_ = rc.SendOpen(r.RemoteAddr)

		winStart := time.Now()
		winCount := 0
		for {
			_ = ws.netConn.SetReadDeadline(time.Now().Add(90 * time.Second))
			op, payload, err := ws.ReadMessage(wsMaxFrameBytes)
			if err != nil {
				if err.Error() == "frame too large" {
					ws.CloseWithCode(4003, "frame too large")
				}
				return
			}
			switch op {
			case 0x08: // close
				return
			case 0x09: // ping
				_ = ws.WriteFrame(0x0A, payload)
			case 0x0A: // pong
			case 0x02: // binary
				if time.Since(winStart) >= time.Second {
					winStart = time.Now()
					winCount = 0
				}
				winCount++
				if winCount > rateLimit {
					st.rateLimited.Add(1)
					ws.CloseWithCode(4002, "rate limited")
					return
				}
				st.framesIn.Add(1)
				st.bytesIn.Add(uint64(len(payload)))
				if err := rc.SendData(payload); err != nil {
					ws.CloseWithCode(4004, "sim disconnected")
					return
				}
			}
		}
	})

	wrapProxy := func(h http.HandlerFunc) http.HandlerFunc {
		return func(w http.ResponseWriter, r *http.Request) {
			ip := requestClientIP(r, svc.TrustProxyHeaders)
			if !tracker.Acquire(ip) {
				st.ipBlocked.Add(1)
				http.Error(w, "too many connections from ip", http.StatusTooManyRequests)
				return
			}
			defer tracker.Release(ip)
			h(w, r)
		}
	}

	// Register external v4 WebSocket proxies from backends.json
	var backends []BackendEntry
	if loadJSON(filepath.Join(dataDir, "backends.json"), &backends) == nil {
		for _, b := range backends {
			if b.Endpoint != "" && b.Endpoint != "/ws" && b.ProxyTarget != "" {
				mux.HandleFunc(b.Endpoint, wrapProxy(makeWSReverseProxy(b.ProxyTarget, b.ProxyTLS)))
				log.Printf("[proxy] registered %s -> %s (tls=%v)", b.Endpoint, b.ProxyTarget, b.ProxyTLS)
			}
		}
	}

	if moeTarget != "" {
		mux.HandleFunc("/ws-moe", wrapProxy(makeWSReverseProxy(moeTarget, false)))
		log.Printf("[proxy] registered /ws-moe -> %s (tls=false)", moeTarget)
	}

	registerAdminRoutes(mux, dataDir, auth, statsSnapshot, svc.TrustProxyHeaders, router, p2p)

	// Strictly allow-listed static file serving (never exposes data/, secrets.json, *.go, *.rs)
	assetsFS := http.StripPrefix("/assets/", http.FileServer(http.Dir(filepath.Join(webDir, "assets"))))
	skinsFS := http.StripPrefix("/skins/", http.FileServer(http.Dir(filepath.Join(webDir, "skins"))))
	botSkinsDir := filepath.Join(dataDir, "bots", "skins")
	botSkinsFS := http.StripPrefix("/bot-skins/", http.FileServer(http.Dir(botSkinsDir)))
	mux.Handle("/assets/", http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		w.Header().Set("Cache-Control", "public, max-age=3600")
		assetsFS.ServeHTTP(w, r)
	}))
	mux.Handle("/skins/", http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		w.Header().Set("Cache-Control", "public, max-age=86400")
		w.Header().Set("X-Content-Type-Options", "nosniff")
		skinsFS.ServeHTTP(w, r)
	}))
	mux.Handle("/bot-skins/", http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		w.Header().Set("Cache-Control", "public, max-age=86400")
		w.Header().Set("X-Content-Type-Options", "nosniff")
		botSkinsFS.ServeHTTP(w, r)
	}))
	replaysDir := filepath.Join(filepath.Dir(webDir), "replays")
	mux.HandleFunc("/replays/", func(w http.ResponseWriter, r *http.Request) {
		name := strings.TrimPrefix(r.URL.Path, "/replays/")
		if name == "" || strings.Contains(name, "/") || strings.Contains(name, "\\") || strings.Contains(name, "..") || !strings.HasSuffix(strings.ToLower(name), ".a2rec") {
			http.NotFound(w, r)
			return
		}
		full := filepath.Join(replaysDir, name)
		w.Header().Set("Content-Type", "application/octet-stream")
		w.Header().Set("Cache-Control", "no-cache")
		http.ServeFile(w, r, full)
	})
	mux.HandleFunc("/", func(w http.ResponseWriter, r *http.Request) {
		p := r.URL.Path
		if p == "/" || p == "/index.html" {
			w.Header().Set("Cache-Control", "no-cache")
			http.ServeFile(w, r, filepath.Join(webDir, "index.html"))
			return
		}
		if p == "/replay.html" {
			w.Header().Set("Cache-Control", "no-cache")
			http.ServeFile(w, r, filepath.Join(webDir, "replay.html"))
			return
		}
		http.NotFound(w, r)
	})

	return mux
}

func main() {
	dataDir := flag.String("data", "../data", "path to V2/data directory")
	webDir := flag.String("web", "../web", "path to V2/web directory")
	listenOverride := flag.String("listen", "", "optional gateway listen address override")
	simOverride := flag.String("sim", "", "optional primary sim INTLINK address override")
	simSecondaryOverride := flag.String("sim-secondary", "", "optional secondary standby sim INTLINK address override")
	clusterModeOverride := flag.String("cluster-mode", "", "optional cluster mode: 'standby' or 'sharded'")
	simShardsOverride := flag.String("sim-shards", "", "optional comma-separated slave shard INTLINK addresses")
	p2pOverride := flag.String("p2p", "", "optional P2P override: 'on' or 'off'")
	rateLimitOverride := flag.Int("rate-limit", 0, "optional per-second WS/RTC frame rate limit override")
	maxIPConnsOverride := flag.Int("max-ip-conns", 0, "optional max concurrent connections per IP override")
	moeTarget := flag.String("moe-target", "", "optional MOE host:port to expose on /ws-moe for side-by-side testing")
	flag.Parse()

	var svc ServicesConfig
	if err := loadJSON(filepath.Join(*dataDir, "services.json"), &svc); err != nil {
		log.Fatalf("load services.json: %v", err)
	}
	if *listenOverride != "" {
		svc.GatewayListen = *listenOverride
	}
	if *simOverride != "" {
		svc.SimIntlinkListen = *simOverride
	}
	if *simSecondaryOverride != "" {
		svc.SimSecondaryIntlink = *simSecondaryOverride
	}
	if *clusterModeOverride != "" {
		svc.ClusterMode = *clusterModeOverride
	}
	if *simShardsOverride != "" {
		parts := strings.Split(*simShardsOverride, ",")
		svc.SimShards = svc.SimShards[:0]
		for _, p := range parts {
			if t := strings.TrimSpace(p); t != "" {
				svc.SimShards = append(svc.SimShards, t)
			}
		}
	}
	p2pEnabled := true
	if svc.P2PEnabled != nil {
		p2pEnabled = *svc.P2PEnabled
	}
	if strings.EqualFold(*p2pOverride, "off") || strings.EqualFold(*p2pOverride, "false") || *p2pOverride == "0" {
		p2pEnabled = false
	} else if strings.EqualFold(*p2pOverride, "on") || strings.EqualFold(*p2pOverride, "true") || *p2pOverride == "1" {
		p2pEnabled = true
	}
	if *rateLimitOverride > 0 {
		svc.RateLimitFramesPerSec = *rateLimitOverride
	}
	if *maxIPConnsOverride > 0 {
		svc.MaxConnectionsPerIP = *maxIPConnsOverride
	}
	var secrets SecretsConfig
	if err := loadJSON(filepath.Join(*dataDir, "secrets.json"), &secrets); err != nil {
		log.Printf("[warn] secrets.json not loaded (%v), assuming empty password", err)
	}

	if err := validateAdminSecurity(svc.GatewayListen, secrets.AdminPassword); err != nil {
		log.Fatalf("security error: %v", err)
	}

	auth, err := NewAdminAuth(secrets.AdminPassword)
	if err != nil {
		log.Fatalf("auth init: %v", err)
	}

	var router *SimRouter
	if strings.EqualFold(svc.ClusterMode, "sharded") {
		router = NewSimRouter(svc.SimIntlinkListen, "", "agar2-v2-gateway", svc.AutoFailover)
		var wc struct {
			Width       float64 `json:"width"`
			Height      float64 `json:"height"`
			FoodAmount  int     `json:"foodAmount"`
			VirusAmount int     `json:"virusAmount"`
		}
		_ = loadJSON(filepath.Join(*dataDir, "world.json"), &wc)
		var bc struct {
			Enabled bool `json:"enabled"`
			Count   int  `json:"count"`
		}
		_ = loadJSON(filepath.Join(*dataDir, "bots", "behavior.json"), &bc)
		totalBots := 0
		if bc.Enabled {
			totalBots = bc.Count
		}
		router.ConfigureSharding(ShardWorldParams{
			Width:        wc.Width,
			Height:       wc.Height,
			TotalFood:    wc.FoodAmount,
			TotalVirus:   wc.VirusAmount,
			TotalBots:    totalBots,
			RebalanceSec: svc.ShardRebalanceSec,
			Margin:       svc.ShardMargin,
		}, svc.SimShards)
	} else {
		router = NewSimRouter(svc.SimIntlinkListen, svc.SimSecondaryIntlink, "agar2-v2-gateway", svc.AutoFailover)
	}
	router.Start()
	defer router.Stop()

	p2p := NewP2PManager(p2pEnabled, svc.P2PStunURLs)

	st := &GatewayStats{startedAt: time.Now()}
	tracker := NewIPConnTracker(svc.MaxConnectionsPerIP)
	mux := buildMux(*dataDir, *webDir, svc, router, p2p, auth, st, tracker, *moeTarget)

	ln, err := net.Listen("tcp", svc.GatewayListen)
	if err != nil {
		log.Fatalf("listen %s: %v", svc.GatewayListen, err)
	}
	srv := &http.Server{
		Handler:           mux,
		ReadHeaderTimeout: 10 * time.Second,
		IdleTimeout:       60 * time.Second,
	}
	log.Printf("[gateway] listening on http://%s (primary=%s, secondary=%s, p2p=%v, autoFailover=%v)", ln.Addr().String(), svc.SimIntlinkListen, svc.SimSecondaryIntlink, p2p.IsEnabled(), svc.AutoFailover)
	log.Fatal(srv.Serve(ln))
}
