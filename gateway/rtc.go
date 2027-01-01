package main

import (
	"encoding/json"
	"io"
	"log"
	"net/http"
	"sync"
	"sync/atomic"
	"time"

	"github.com/pion/webrtc/v4"
)

type P2PManager struct {
	enabled  atomic.Bool
	stunURLs []string
	api      *webrtc.API
}

func NewP2PManager(enabled bool, stunURLs []string) *P2PManager {
	if len(stunURLs) == 0 {
		stunURLs = []string{
			"stun:stun.l.google.com:19302",
			"stun:stun.cloudflare.com:3478",
		}
	}
	se := webrtc.SettingEngine{}
	se.SetICETimeouts(5*time.Second, 15*time.Second, 2*time.Second)
	api := webrtc.NewAPI(webrtc.WithSettingEngine(se))

	m := &P2PManager{
		stunURLs: stunURLs,
		api:      api,
	}
	m.enabled.Store(enabled)
	return m
}

func (m *P2PManager) IsEnabled() bool {
	return m.enabled.Load()
}

func (m *P2PManager) SetEnabled(v bool) {
	m.enabled.Store(v)
}

func (m *P2PManager) StunURLs() []string {
	out := make([]string, len(m.stunURLs))
	copy(out, m.stunURLs)
	return out
}

func (m *P2PManager) MakeOfferHandler(
	router *SimRouter,
	st *GatewayStats,
	tracker *IPConnTracker,
	trustProxy bool,
	rateLimit int,
) http.HandlerFunc {
	if rateLimit <= 0 {
		rateLimit = 120
	}
	return func(w http.ResponseWriter, r *http.Request) {
		w.Header().Set("Content-Type", "application/json")
		if r.Method != http.MethodPost {
			w.WriteHeader(http.StatusMethodNotAllowed)
			_ = json.NewEncoder(w).Encode(map[string]string{"error": "method not allowed"})
			return
		}
		if !m.IsEnabled() {
			w.WriteHeader(http.StatusForbidden)
			_ = json.NewEncoder(w).Encode(map[string]string{"error": "p2p disabled"})
			return
		}
		ip := requestClientIP(r, trustProxy)
		if !tracker.Acquire(ip) {
			st.ipBlocked.Add(1)
			w.WriteHeader(http.StatusTooManyRequests)
			_ = json.NewEncoder(w).Encode(map[string]string{"error": "too many connections from ip"})
			return
		}
		var releaseOnce sync.Once
		releaseIP := func() {
			releaseOnce.Do(func() {
				tracker.Release(ip)
			})
		}

		body, err := io.ReadAll(io.LimitReader(r.Body, 64*1024))
		if err != nil {
			releaseIP()
			w.WriteHeader(http.StatusBadRequest)
			_ = json.NewEncoder(w).Encode(map[string]string{"error": "read body failed"})
			return
		}
		var offer webrtc.SessionDescription
		if err := json.Unmarshal(body, &offer); err != nil || offer.SDP == "" {
			releaseIP()
			w.WriteHeader(http.StatusBadRequest)
			_ = json.NewEncoder(w).Encode(map[string]string{"error": "invalid sdp offer"})
			return
		}
		offer.Type = webrtc.SDPTypeOffer

		cfg := webrtc.Configuration{
			ICEServers: []webrtc.ICEServer{{URLs: m.stunURLs}},
		}
		pc, err := m.api.NewPeerConnection(cfg)
		if err != nil {
			releaseIP()
			w.WriteHeader(http.StatusInternalServerError)
			_ = json.NewEncoder(w).Encode(map[string]string{"error": "peer connection error"})
			return
		}

		var dcOpened atomic.Bool
		var pcCloseOnce sync.Once
		closePC := func() {
			pcCloseOnce.Do(func() {
				_ = pc.Close()
				releaseIP()
			})
		}

		// Close abandoned offer if DataChannel never opens
		go func() {
			time.Sleep(15 * time.Second)
			if !dcOpened.Load() {
				closePC()
			}
		}()

		pc.OnConnectionStateChange(func(state webrtc.PeerConnectionState) {
			if state == webrtc.PeerConnectionStateFailed || state == webrtc.PeerConnectionStateClosed {
				closePC()
			}
		})

		pc.OnDataChannel(func(dc *webrtc.DataChannel) {
			if dc.Label() != "agar2" {
				_ = dc.Close()
				return
			}
			var rc *RoutedConn
			var registered atomic.Bool
			var counted atomic.Bool
			var winMu sync.Mutex
			winStart := time.Now()
			winCount := 0

			cleanup := func() {
				if registered.CompareAndSwap(true, false) && rc != nil {
					rc.Close(0)
				}
				if counted.CompareAndSwap(true, false) {
					st.p2pActiveConns.Add(-1)
				}
				closePC()
			}

			var regOnce sync.Once
			ensureRegistered := func() bool {
				regOnce.Do(func() {
					dcOpened.Store(true)
					c, err := router.RegisterConn(func(msgType byte, payload []byte) {
						switch msgType {
						case msgData:
							st.framesOut.Add(1)
							st.bytesOut.Add(uint64(len(payload)))
							_ = dc.Send(payload)
						case msgClose:
							if len(payload) > 0 && payload[0] == closeReasonMigrating {
								// Send 1-byte migrating marker so client reconnects in ~150ms
								_ = dc.Send([]byte{0xFF})
							}
							_ = dc.Close()
							cleanup()
						}
					})
					if err != nil {
						_ = dc.Close()
						closePC()
						return
					}
					rc = c
					registered.Store(true)
					st.p2pActiveConns.Add(1)
					counted.Store(true)
					_ = rc.SendOpen("p2p:" + ip)
				})
				return registered.Load() && rc != nil
			}

			dc.OnOpen(func() {
				ensureRegistered()
			})

			dc.OnMessage(func(msg webrtc.DataChannelMessage) {
				if !ensureRegistered() {
					return
				}
				if len(msg.Data) > wsMaxFrameBytes {
					_ = dc.Close()
					cleanup()
					return
				}
				winMu.Lock()
				if time.Since(winStart) >= time.Second {
					winStart = time.Now()
					winCount = 0
				}
				winCount++
				over := winCount > rateLimit
				winMu.Unlock()
				if over {
					st.rateLimited.Add(1)
					_ = dc.Close()
					cleanup()
					return
				}
				st.framesIn.Add(1)
				st.bytesIn.Add(uint64(len(msg.Data)))
				if err := rc.SendData(msg.Data); err != nil {
					_ = dc.Close()
					cleanup()
				}
			})

			dc.OnClose(cleanup)
			dc.OnError(func(err error) {
				log.Printf("[rtc] datachannel error (%s): %v", ip, err)
				cleanup()
			})
		})

		if err := pc.SetRemoteDescription(offer); err != nil {
			closePC()
			w.WriteHeader(http.StatusBadRequest)
			_ = json.NewEncoder(w).Encode(map[string]string{"error": "set remote description failed"})
			return
		}
		answer, err := pc.CreateAnswer(nil)
		if err != nil {
			closePC()
			w.WriteHeader(http.StatusInternalServerError)
			_ = json.NewEncoder(w).Encode(map[string]string{"error": "create answer failed"})
			return
		}
		gatherComplete := webrtc.GatheringCompletePromise(pc)
		if err := pc.SetLocalDescription(answer); err != nil {
			closePC()
			w.WriteHeader(http.StatusInternalServerError)
			_ = json.NewEncoder(w).Encode(map[string]string{"error": "set local description failed"})
			return
		}
		select {
		case <-gatherComplete:
		case <-time.After(4 * time.Second):
		}

		localDesc := pc.LocalDescription()
		if localDesc == nil {
			closePC()
			w.WriteHeader(http.StatusInternalServerError)
			_ = json.NewEncoder(w).Encode(map[string]string{"error": "no local description"})
			return
		}
		_ = json.NewEncoder(w).Encode(map[string]string{
			"type": "answer",
			"sdp":  localDesc.SDP,
		})
	}
}
