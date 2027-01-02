// Package keeper は、占有のキューの 1 つのグループ（1 つの機械）の資源の係が、1 回に何をするかを今の状態から決める。
//
// 係は、変わった瞬間の知らせではなく今の状態から動く（level-based）。入力は、グループの要求の一覧、機械の常駐が読む
// Lease の注記、グループを止める印があるか、最後に起こした時刻、今の時刻。出力は、Lease に書く注記の変更と、起こす・
// グループを止める・止めを外すのどれをするか。k8s の API にも時計にも触らないので、同じ入力からは同じ出力が出る。
//
// 注記の名前は使う側が接頭辞で決める（[Names]）。値の形（写しの JSON・頼みと答えの形）は、機械の常駐と合わせる。
package keeper

import (
	"encoding/json"
	"fmt"
	"strings"
	"time"
	"unicode/utf16"
)

// Names は、Lease と要求の注記の名前。使う側の接頭辞から [NewNames] で作る。
type Names struct {
	// Occupancy は、受け取り中の占有の写し。受け取り中が無ければ注記が無い。
	Occupancy string
	// AgentSeen は、常駐の生存の印（クラスタの時刻の RFC 3339）。
	AgentSeen string
	// Recovery は、常駐が復旧中だけ書く記録。
	Recovery string
	// SleepRequest は、眠ってほしいの頼みごと（「<ID> normal|force」）。
	SleepRequest string
	// SleepAnswer は、常駐の答え（「<ID> sleeping|dropped|busy-job <uid>|busy-recovery」）。
	SleepAnswer string
}

// NewNames は、接頭辞（例：example.invalid/）から注記の名前を作る。
func NewNames(prefix string) Names {
	return Names{
		Occupancy:    prefix + "occupancy",
		AgentSeen:    prefix + "agent-seen",
		Recovery:     prefix + "recovery",
		SleepRequest: prefix + "sleep-request",
		SleepAnswer:  prefix + "sleep-answer",
	}
}

// StayValue は、要求の「終わっても眠らせない」の注記（名前は使う側が引数で渡す）の値。
const StayValue = "stay"

// LingerValue は、同じ注記の「終わってからしばらく眠らせない」の値。しばらくの長さは [Observed.Linger]。
// 続けて使う見込みの使い手（例：会話の合間にモデルを何度も呼ぶ）が、呼ぶたびに機械を起こし直さないためのもの。
// 眠らせないだけで、待っている次の要求はいつもどおり受け取られる。
const LingerValue = "linger"

// AwakeWithin は、生存の印がこの長さのうちに書かれていれば起きているとみなす長さ。
// 常駐が 30 秒おきに書くとして、3 回ぶん。
const AwakeWithin = 90 * time.Second

// WakeEvery は、起きていないあいだに起こし直す間隔（WoL の魔法のパケットは届いたかが分からないので、送り直す）。
const WakeEvery = 60 * time.Second

// MaxAnnotationLength は、常駐が読める注記の値の長さの上限。
const MaxAnnotationLength = 256

// State は、要求の status.state。
type State string

// 要求の状態。
const (
	Queued     State = "Queued"
	InFlight   State = "InFlight"
	Deleted    State = "Deleted"
	Cancelled  State = "Cancelled"
	DeadLetter State = "DeadLetter"
	Expired    State = "Expired"
	Rejected   State = "Rejected"
)

// Message は、グループの要求 1 件から、係が使う項目だけを写したもの。
type Message struct {
	// UID は要求の metadata.uid。
	UID string
	// HolderKind は spec.holder.kind。
	HolderKind string
	// HolderClass は、占有者のクラスを 1 つの語にしたもの（占有者のどの項目かは、使う側が種類ごとに決める）。
	HolderClass string
	// Purpose は spec.purpose.kind。
	Purpose string
	State   State
	// VisibleAt は status.visibleAt（受け取り中の期限）。
	VisibleAt time.Time
	// EndedAt は status.endedAt（終わっていなければ零値）。
	EndedAt time.Time
	// OnEnd は、要求の「終わっても眠らせない」の注記の値。
	OnEnd string
}

// Observed は、係が 1 回に読むもの。
type Observed struct {
	// Now は今の時刻。Lease を読んだ応答の Date ヘッダーの時刻を渡す（生存の印と同じ時計で比べるため）。
	Now time.Time
	// Messages は、キューのグループの要求の全部。
	Messages []Message
	// Lease は、常駐が読む Lease の注記。
	Lease map[string]string
	// Paused は、グループを止める印（OccupancyGroupPause）があるか。
	Paused bool
	// LastWakeAt は、係が最後に起こした時刻（起こしていなければ零値）。
	LastWakeAt time.Time
	// Linger は、最後に終わった占有の注記が [LingerValue] のとき、終わってから眠らせる頼みを出すまでの長さ（使う側の設定）。
	Linger time.Duration
}

// Plan は、係が 1 回にすること。
type Plan struct {
	// Annotations は Lease の注記の変更。値が nil なら消す。
	Annotations map[string]*string
	// Wake は、機械を起こすか。
	Wake bool
	// Pause は、グループを止める印を作るか（true）・消すか（false）・そのままか（nil）。
	Pause *bool
	// Problems は、写せなかったことなど、知らせに出すこと。
	Problems []string
}

// occupancyCopy は、写しの注記の JSON。
type occupancyCopy struct {
	UID       string `json:"uid"`
	Kind      string `json:"kind"`
	Class     string `json:"class"`
	Purpose   string `json:"purpose"`
	VisibleAt string `json:"visibleAt"`
}

// Decide は、今の状態から、係が 1 回にすることを決める。
func Decide(o Observed, n Names) Plan {
	p := Plan{Annotations: map[string]*string{}}

	var inFlight []Message
	queued := false
	for _, m := range o.Messages {
		switch m.State {
		case InFlight:
			inFlight = append(inFlight, m)
		case Queued:
			queued = true
		}
	}

	// 受け取り中の写し。順番係の決まりでは 1 つのグループに受け取り中は 1 件まで。
	// 2 件以上あれば、順番係の決まりが破れているので、写さずに消し（常駐は扉を閉める）、知らせる。
	switch {
	case len(inFlight) == 1:
		v, err := occupancyValue(inFlight[0])
		if err != nil {
			p.Problems = append(p.Problems, err.Error())
			setIfDifferent(&p, o.Lease, n.Occupancy, nil)
		} else {
			setIfDifferent(&p, o.Lease, n.Occupancy, &v)
		}
	case len(inFlight) > 1:
		p.Problems = append(p.Problems, fmt.Sprintf("受け取り中が %d 件ある（1 件までのはず）", len(inFlight)))
		setIfDifferent(&p, o.Lease, n.Occupancy, nil)
	default:
		setIfDifferent(&p, o.Lease, n.Occupancy, nil)
	}

	// 復旧中ならグループを止め、復旧が終わったら止めを外す。
	_, recovering := o.Lease[n.Recovery]
	if recovering != o.Paused {
		v := recovering
		p.Pause = &v
	}

	awake := isAwake(o.Lease, n.AgentSeen, o.Now)

	// 受け取り中があって起きていなければ、起こす。
	if len(inFlight) > 0 && !awake && (o.LastWakeAt.IsZero() || o.Now.Sub(o.LastWakeAt) >= WakeEvery) {
		p.Wake = true
	}

	// 受け取り中も待ちも無く、起きていて、最後に終わった占有がまだ頼みを出していなければ、眠らせる頼みを出す。
	// 待ちがあれば出さない：前の占有が終わってから次が受け取られるまでの間に頼むと、常駐が次の占有の前に眠る。
	if len(inFlight) == 0 && !queued && awake && !recovering {
		if last, ok := lastEnded(o.Messages); ok && last.OnEnd != StayValue && !lingering(last, o) && !answeredOrAsked(o.Lease, n, last.UID) {
			v := last.UID + " normal"
			setIfDifferent(&p, o.Lease, n.SleepRequest, &v)
		}
	}

	// 受け取り中か待ちがあるのに、この係が出した頼み（ID がグループの要求の uid）に常駐がまだ答えていなければ、取り下げる。
	// 頼みを出した後に次の占有が来たとき、常駐が次の占有の前で眠らないようにする。ほかの者の頼み（ID が要求の uid でない）は消さない。
	if len(inFlight) > 0 || queued {
		if v, ok := o.Lease[n.SleepRequest]; ok && ownRequest(o.Messages, v) {
			setIfDifferent(&p, o.Lease, n.SleepRequest, nil)
		}
	}

	return p
}

// lingering は、最後に終わった占有が linger で、終わってから Linger の長さがまだたっていないか。
func lingering(last Message, o Observed) bool {
	return last.OnEnd == LingerValue && o.Now.Sub(last.EndedAt) < o.Linger
}

// occupancyValue は、写しの注記の値（ASCII の JSON、256 文字まで）を作る。
func occupancyValue(m Message) (string, error) {
	if m.VisibleAt.IsZero() {
		return "", fmt.Errorf("受け取り中の要求 %s に期限（status.visibleAt）が無い", m.UID)
	}
	b, err := json.Marshal(occupancyCopy{
		UID:       m.UID,
		Kind:      m.HolderKind,
		Class:     m.HolderClass,
		Purpose:   m.Purpose,
		VisibleAt: m.VisibleAt.UTC().Format(time.RFC3339),
	})
	if err != nil {
		return "", fmt.Errorf("要求 %s の写しを JSON にできない：%w", m.UID, err)
	}
	v := asciiJSON(string(b))
	if len(v) > MaxAnnotationLength {
		return "", fmt.Errorf("要求 %s の写しが %d 文字で、上限の %d 文字を超える", m.UID, len(v), MaxAnnotationLength)
	}
	return v, nil
}

// asciiJSON は、JSON の中の ASCII でない文字を \uXXXX にする（常駐が ASCII だけの値を読むため）。
// encoding/json は < > & を \u003c などにするので、それもそのまま ASCII のまま残る。
func asciiJSON(s string) string {
	var b strings.Builder
	for _, r := range s {
		if r < 0x80 {
			b.WriteRune(r)
			continue
		}
		for _, u := range utf16.Encode([]rune{r}) {
			fmt.Fprintf(&b, `\u%04x`, u)
		}
	}
	return b.String()
}

func isAwake(lease map[string]string, key string, now time.Time) bool {
	v, ok := lease[key]
	if !ok {
		return false
	}
	seen, err := time.Parse(time.RFC3339, v)
	if err != nil {
		return false
	}
	d := now.Sub(seen)
	return d >= -AwakeWithin && d <= AwakeWithin
}

// lastEnded は、受け取り中になった後に終わった要求のうち、いちばん最後に終わったものを返す。
func lastEnded(ms []Message) (Message, bool) {
	var last Message
	found := false
	for _, m := range ms {
		// 待ちのまま終わった要求（取り下げ・時間切れ・断り）は、機械を使っていないので数えない。
		if m.State != Deleted && m.State != DeadLetter {
			continue
		}
		if m.EndedAt.IsZero() {
			continue
		}
		if !found || m.EndedAt.After(last.EndedAt) || (m.EndedAt.Equal(last.EndedAt) && m.UID > last.UID) {
			last, found = m, true
		}
	}
	return last, found
}

// answeredOrAsked は、この ID の頼みをもう出したか、常駐がもう答えたかを返す。
// ownRequest は、眠らせる頼みの値（「<ID> normal|force」）の ID が、グループの要求の uid か（この係が出した頼みか）を返す。
func ownRequest(ms []Message, request string) bool {
	id, _, _ := strings.Cut(request, " ")
	for _, m := range ms {
		if m.UID == id {
			return true
		}
	}
	return false
}

func answeredOrAsked(lease map[string]string, n Names, id string) bool {
	if v, ok := lease[n.SleepRequest]; ok && strings.HasPrefix(v, id+" ") {
		return true
	}
	if v, ok := lease[n.SleepAnswer]; ok && strings.HasPrefix(v, id+" ") {
		return true
	}
	return false
}

func setIfDifferent(p *Plan, lease map[string]string, key string, v *string) {
	cur, ok := lease[key]
	if v == nil {
		if ok {
			p.Annotations[key] = nil
		} else {
			delete(p.Annotations, key)
		}
		return
	}
	if ok && cur == *v {
		delete(p.Annotations, key)
		return
	}
	p.Annotations[key] = v
}
