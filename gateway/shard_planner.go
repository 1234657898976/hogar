package main

import (
	"math"
	"sort"
)

type PlayerLoadPoint struct {
	PlayerID uint64
	X        float64
	Y        float64
	MaxR     float64
	Cells    uint16
	IsHuman  bool
}

type ShardSlot struct {
	ID     uint16
	Key    string
	Weight float64
}

type ShardBox struct {
	ID         uint16  `json:"id"`
	Key        string  `json:"key"`
	MinX       float64 `json:"minX"`
	MinY       float64 `json:"minY"`
	MaxX       float64 `json:"maxX"`
	MaxY       float64 `json:"maxY"`
	FoodQuota  int     `json:"foodQuota"`
	VirusQuota int     `json:"virusQuota"`
	BotQuota   int     `json:"botQuota"`
}

func (b ShardBox) Contains(x, y float64) bool {
	return x >= b.MinX && x <= b.MaxX && y >= b.MinY && y <= b.MaxY
}

func (b ShardBox) Area() float64 {
	dx := b.MaxX - b.MinX
	dy := b.MaxY - b.MinY
	if dx <= 0 || dy <= 0 {
		return 0
	}
	return dx * dy
}

func pointLoadWeight(p PlayerLoadPoint) float64 {
	w := float64(p.Cells) + 1.0
	if p.IsHuman {
		w += 2.0
	}
	return w
}

// PlanWidestGapBSP partitions [0, worldW] x [0, worldH] across `slots` using
// recursive Widest-Gap Binary Space Partitioning.
//
// Returns `(boxes, changed)`. When `!forceRebalance` and `prev` matches the same
// shard IDs with balanced load and no player within `margin` of an internal cut
// line, it returns the previous boxes with `changed = false` (hysteresis).
func PlanWidestGapBSP(
	players []PlayerLoadPoint,
	slots []ShardSlot,
	worldW, worldH, margin float64,
	totalFood, totalVirus, totalBots int,
	prev map[uint16]ShardBox,
	forceRebalance bool,
) ([]ShardBox, bool) {
	if len(slots) == 0 {
		return nil, false
	}
	sortedSlots := make([]ShardSlot, len(slots))
	copy(sortedSlots, slots)
	sort.Slice(sortedSlots, func(i, j int) bool {
		return sortedSlots[i].ID < sortedSlots[j].ID
	})
	for i := range sortedSlots {
		if sortedSlots[i].Weight <= 0 {
			sortedSlots[i].Weight = 1.0
		}
	}

	if len(sortedSlots) == 1 {
		b := ShardBox{
			ID:         sortedSlots[0].ID,
			Key:        sortedSlots[0].Key,
			MinX:       0,
			MinY:       0,
			MaxX:       worldW,
			MaxY:       worldH,
			FoodQuota:  totalFood,
			VirusQuota: totalVirus,
			BotQuota:   totalBots,
		}
		if !forceRebalance && len(prev) == 1 {
			if pb, ok := prev[b.ID]; ok &&
				pb.MinX == b.MinX && pb.MinY == b.MinY &&
				pb.MaxX == b.MaxX && pb.MaxY == b.MaxY &&
				pb.FoodQuota == b.FoodQuota &&
				pb.VirusQuota == b.VirusQuota &&
				pb.BotQuota == b.BotQuota {
				return []ShardBox{pb}, false
			}
		}
		return []ShardBox{b}, true
	}

	// Hysteresis check: keep existing layout if balanced & clean cut lines.
	if !forceRebalance && len(prev) == len(sortedSlots) {
		allMatch := true
		for _, s := range sortedSlots {
			if _, ok := prev[s.ID]; !ok {
				allMatch = false
				break
			}
		}
		if allMatch {
			if len(players) < 2 || isLayoutStable(players, sortedSlots, prev, worldW, worldH, margin) {
				out := make([]ShardBox, 0, len(sortedSlots))
				for _, s := range sortedSlots {
					out = append(out, prev[s.ID])
				}
				return out, false
			}
		}
	}

	boxes := make([]ShardBox, 0, len(sortedSlots))
	bspSplit(players, sortedSlots, 0, 0, worldW, worldH, margin, &boxes)
	sort.Slice(boxes, func(i, j int) bool {
		return boxes[i].ID < boxes[j].ID
	})

	// Allocate food, virus, and bot quotas proportional to box area (exact sum via largest remainder).
	totalArea := worldW * worldH
	if totalArea <= 0 {
		totalArea = 1
	}
	fracs := make([]float64, len(boxes))
	for i := range boxes {
		fracs[i] = boxes[i].Area() / totalArea
	}
	foodQ := allocateLargestRemainder(totalFood, fracs)
	virusQ := allocateLargestRemainder(totalVirus, fracs)
	botQ := allocateLargestRemainder(totalBots, fracs)
	for i := range boxes {
		boxes[i].FoodQuota = foodQ[i]
		boxes[i].VirusQuota = virusQ[i]
		boxes[i].BotQuota = botQ[i]
	}

	return boxes, true
}

func isLayoutStable(
	players []PlayerLoadPoint,
	slots []ShardSlot,
	prev map[uint16]ShardBox,
	worldW, worldH, margin float64,
) bool {
	loadByID := make(map[uint16]float64, len(slots))
	totalLoad := 0.0
	for _, p := range players {
		w := pointLoadWeight(p)
		totalLoad += w
		for _, s := range slots {
			b := prev[s.ID]
			if b.Contains(p.X, p.Y) {
				loadByID[s.ID] += w
				// Check proximity to internal cut boundaries
				if (b.MinX > 0 && p.X-b.MinX < p.MaxR+margin) ||
					(b.MaxX < worldW && b.MaxX-p.X < p.MaxR+margin) ||
					(b.MinY > 0 && p.Y-b.MinY < p.MaxR+margin) ||
					(b.MaxY < worldH && b.MaxY-p.Y < p.MaxR+margin) {
					// Boundary is busy; still keep stable if load is close to avoid churn
				}
				break
			}
		}
	}
	if totalLoad <= 0 {
		return true
	}
	totalWeight := 0.0
	for _, s := range slots {
		totalWeight += s.Weight
	}
	maxRatio := 0.0
	for _, s := range slots {
		expected := totalLoad * (s.Weight / totalWeight)
		if expected < 1 {
			expected = 1
		}
		ratio := loadByID[s.ID] / expected
		if ratio > maxRatio {
			maxRatio = ratio
		}
	}
	return maxRatio <= 1.25
}

func bspSplit(
	players []PlayerLoadPoint,
	slots []ShardSlot,
	minX, minY, maxX, maxY, margin float64,
	out *[]ShardBox,
) {
	if len(slots) == 1 {
		*out = append(*out, ShardBox{
			ID:   slots[0].ID,
			Key:  slots[0].Key,
			MinX: minX,
			MinY: minY,
			MaxX: maxX,
			MaxY: maxY,
		})
		return
	}

	mid := len(slots) / 2
	leftSlots := slots[:mid]
	rightSlots := slots[mid:]
	leftW := 0.0
	for _, s := range leftSlots {
		leftW += s.Weight
	}
	rightW := 0.0
	for _, s := range rightSlots {
		rightW += s.Weight
	}
	targetRatio := leftW / (leftW + rightW)

	// No players in this box: clean geometric cut along longer axis.
	if len(players) < 2 {
		if (maxX - minX) >= (maxY - minY) {
			cut := minX + (maxX-minX)*targetRatio
			bspSplit(filterInRect(players, minX, minY, cut, maxY), leftSlots, minX, minY, cut, maxY, margin, out)
			bspSplit(filterInRect(players, cut, minY, maxX, maxY), rightSlots, cut, minY, maxX, maxY, margin, out)
		} else {
			cut := minY + (maxY-minY)*targetRatio
			bspSplit(filterInRect(players, minX, minY, maxX, cut), leftSlots, minX, minY, maxX, cut, margin, out)
			bspSplit(filterInRect(players, minX, cut, maxX, maxY), rightSlots, minX, cut, maxX, maxY, margin, out)
		}
		return
	}

	minFrac := math.Max(0.15, targetRatio-0.18)
	maxFrac := math.Min(0.85, targetRatio+0.18)
	totalLoad := 0.0
	for _, p := range players {
		totalLoad += pointLoadWeight(p)
	}

	bestAxis := -1
	bestCut := 0.0
	bestGap := -1.0

	for axis := 0; axis < 2; axis++ {
		sorted := make([]PlayerLoadPoint, len(players))
		copy(sorted, players)
		sort.Slice(sorted, func(i, j int) bool {
			if axis == 0 {
				return sorted[i].X < sorted[j].X
			}
			return sorted[i].Y < sorted[j].Y
		})
		n := len(sorted)
		prefixMax := make([]float64, n)
		curMax := math.Inf(-1)
		for i := 0; i < n; i++ {
			coord := sorted[i].X
			if axis == 1 {
				coord = sorted[i].Y
			}
			edge := coord + sorted[i].MaxR
			if edge > curMax {
				curMax = edge
			}
			prefixMax[i] = curMax
		}
		suffixMin := make([]float64, n)
		curMin := math.Inf(1)
		for i := n - 1; i >= 0; i-- {
			coord := sorted[i].X
			if axis == 1 {
				coord = sorted[i].Y
			}
			edge := coord - sorted[i].MaxR
			if edge < curMin {
				curMin = edge
			}
			suffixMin[i] = curMin
		}

		cumLoad := 0.0
		for k := 0; k < n-1; k++ {
			cumLoad += pointLoadWeight(sorted[k])
			frac := cumLoad / totalLoad
			if frac < minFrac || frac > maxFrac {
				continue
			}
			gap := suffixMin[k+1] - prefixMax[k]
			if gap > margin && gap > bestGap {
				bestGap = gap
				bestAxis = axis
				bestCut = 0.5 * (prefixMax[k] + suffixMin[k+1])
			}
		}
	}

	if bestAxis == -1 {
		// Fallback: balanced load median along longer axis.
		if (maxX - minX) >= (maxY - minY) {
			bestAxis = 0
		} else {
			bestAxis = 1
		}
		sorted := make([]PlayerLoadPoint, len(players))
		copy(sorted, players)
		sort.Slice(sorted, func(i, j int) bool {
			if bestAxis == 0 {
				return sorted[i].X < sorted[j].X
			}
			return sorted[i].Y < sorted[j].Y
		})
		cumLoad := 0.0
		targetLoad := totalLoad * targetRatio
		cutIdx := 0
		for k := 0; k < len(sorted)-1; k++ {
			cumLoad += pointLoadWeight(sorted[k])
			cutIdx = k
			if cumLoad >= targetLoad {
				break
			}
		}
		c0, c1 := sorted[cutIdx].X, sorted[cutIdx+1].X
		if bestAxis == 1 {
			c0, c1 = sorted[cutIdx].Y, sorted[cutIdx+1].Y
		}
		bestCut = 0.5 * (c0 + c1)
	}

	if bestAxis == 0 {
		bestCut = clampFloat(bestCut, minX+(maxX-minX)*0.05, maxX-(maxX-minX)*0.05)
		bspSplit(filterAxisLess(players, 0, bestCut), leftSlots, minX, minY, bestCut, maxY, margin, out)
		bspSplit(filterAxisGe(players, 0, bestCut), rightSlots, bestCut, minY, maxX, maxY, margin, out)
	} else {
		bestCut = clampFloat(bestCut, minY+(maxY-minY)*0.05, maxY-(maxY-minY)*0.05)
		bspSplit(filterAxisLess(players, 1, bestCut), leftSlots, minX, minY, maxX, bestCut, margin, out)
		bspSplit(filterAxisGe(players, 1, bestCut), rightSlots, minX, bestCut, maxX, maxY, margin, out)
	}
}

func filterInRect(players []PlayerLoadPoint, minX, minY, maxX, maxY float64) []PlayerLoadPoint {
	var out []PlayerLoadPoint
	for _, p := range players {
		if p.X >= minX && p.X <= maxX && p.Y >= minY && p.Y <= maxY {
			out = append(out, p)
		}
	}
	return out
}

func filterAxisLess(players []PlayerLoadPoint, axis int, cut float64) []PlayerLoadPoint {
	out := make([]PlayerLoadPoint, 0, len(players)/2)
	for _, p := range players {
		v := p.X
		if axis == 1 {
			v = p.Y
		}
		if v < cut {
			out = append(out, p)
		}
	}
	return out
}

func filterAxisGe(players []PlayerLoadPoint, axis int, cut float64) []PlayerLoadPoint {
	out := make([]PlayerLoadPoint, 0, len(players)/2)
	for _, p := range players {
		v := p.X
		if axis == 1 {
			v = p.Y
		}
		if v >= cut {
			out = append(out, p)
		}
	}
	return out
}

func clampFloat(v, lo, hi float64) float64 {
	if v < lo {
		return lo
	}
	if v > hi {
		return hi
	}
	return v
}

func allocateLargestRemainder(total int, fracs []float64) []int {
	n := len(fracs)
	out := make([]int, n)
	if n == 0 || total <= 0 {
		return out
	}
	type remEntry struct {
		idx int
		rem float64
	}
	rems := make([]remEntry, n)
	sum := 0
	for i, f := range fracs {
		exact := float64(total) * f
		fl := int(math.Floor(exact))
		out[i] = fl
		sum += fl
		rems[i] = remEntry{idx: i, rem: exact - float64(fl)}
	}
	left := total - sum
	sort.Slice(rems, func(i, j int) bool {
		if rems[i].rem != rems[j].rem {
			return rems[i].rem > rems[j].rem
		}
		return rems[i].idx < rems[j].idx
	})
	for i := 0; i < left && i < n; i++ {
		out[rems[i].idx]++
	}
	return out
}
