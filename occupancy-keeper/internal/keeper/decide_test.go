package keeper

import (
	"strings"
	"testing"
	"time"
)

var now = time.Date(2027, 1, 2, 5, 0, 0, 0, time.UTC)

var names = NewNames("example.invalid/")

func rfc(t time.Time) string { return t.UTC().Format(time.RFC3339) }

func ptr(s string) *string { return &s }

func nightly(state State) Message {
	return Message{
		UID: "3f2a9c00-0000-4000-8000-000000000001", HolderKind: "workflow", HolderClass: "ci/nightly",
		Purpose: "nightly", State: state, VisibleAt: now.Add(600 * time.Second),
	}
}

// 受け取り中の占有が、常駐の読む形で Lease に写るか。
func TestOccupancyCopiedInTheAgentsFormat(t *testing.T) {
	want := `{"uid":"3f2a9c00-0000-4000-8000-000000000001","kind":"workflow","class":"ci/nightly","purpose":"nightly","visibleAt":"2027-01-02T05:10:00Z"}`
	p := Decide(Observed{Now: now, Messages: []Message{nightly(InFlight)}, Lease: map[string]string{}}, names)
	got := p.Annotations[names.Occupancy]
	if got == nil || *got != want {
		t.Fatalf("写し = %v、期待 %s", got, want)
	}
}

// ASCII でない文字が入っても、注記は ASCII だけになるか。
func TestOccupancyCopyIsASCII(t *testing.T) {
	m := nightly(InFlight)
	m.HolderClass = "人"
	p := Decide(Observed{Now: now, Messages: []Message{m}, Lease: map[string]string{}}, names)
	got := p.Annotations[names.Occupancy]
	if got == nil || !strings.Contains(*got, `"class":"\u4eba"`) {
		t.Fatalf("写し = %v", got)
	}
	for _, r := range *got {
		if r < ' ' || r > '~' {
			t.Fatalf("ASCII でない文字 %q が入っている", r)
		}
	}
}

// 写しの長さが上限の前後で、写すか・写さずに知らせるか。
func TestOccupancyCopyLengthLimit(t *testing.T) {
	base := nightly(InFlight)
	base.HolderClass = ""
	v, err := occupancyValue(base)
	if err != nil {
		t.Fatal(err)
	}
	room := MaxAnnotationLength - len(v)
	for _, c := range []struct {
		extra  int
		copied bool
	}{{room, true}, {room + 1, false}} {
		m := base
		m.HolderClass = strings.Repeat("a", c.extra)
		p := Decide(Observed{Now: now, Messages: []Message{m}, Lease: map[string]string{names.Occupancy: "古い写し"}}, names)
		got, changed := p.Annotations[names.Occupancy]
		if c.copied && (got == nil || len(*got) != MaxAnnotationLength || len(p.Problems) != 0) {
			t.Errorf("クラス %d 文字：写すはずが %v・%v", c.extra, got, p.Problems)
		}
		if !c.copied && (!changed || got != nil || len(p.Problems) != 1) {
			t.Errorf("クラス %d 文字：消して知らせるはずが %v・%v", c.extra, got, p.Problems)
		}
	}
}

// 受け取り中の数ごとに、写しの注記がどうなるか。
func TestOccupancyAnnotationByInFlightCount(t *testing.T) {
	same, _ := occupancyValue(nightly(InFlight))
	second := nightly(InFlight)
	second.UID = "3f2a9c00-0000-4000-8000-000000000002"
	cases := []struct {
		name     string
		messages []Message
		current  *string
		change   bool
		value    *string
		problems int
	}{
		{"受け取り中 0 件・注記あり", []Message{nightly(Queued)}, ptr(same), true, nil, 0},
		{"受け取り中 0 件・注記なし", []Message{nightly(Deleted)}, nil, false, nil, 0},
		{"受け取り中 1 件・同じ注記", []Message{nightly(InFlight)}, ptr(same), false, nil, 0},
		{"受け取り中 1 件・注記なし", []Message{nightly(InFlight)}, nil, true, ptr(same), 0},
		{"受け取り中 2 件", []Message{nightly(InFlight), second}, ptr(same), true, nil, 1},
	}
	for _, c := range cases {
		lease := map[string]string{}
		if c.current != nil {
			lease[names.Occupancy] = *c.current
		}
		p := Decide(Observed{Now: now, Messages: c.messages, Lease: lease}, names)
		got, changed := p.Annotations[names.Occupancy]
		if changed != c.change || (c.value == nil) != (got == nil) || (got != nil && *got != *c.value) || len(p.Problems) != c.problems {
			t.Errorf("%s：変更 %v・値 %v・知らせ %v", c.name, changed, got, p.Problems)
		}
	}
}

// 復旧の記録と止める印の組ごとに、グループを止めるか・止めを外すか。
func TestPauseFollowsRecovery(t *testing.T) {
	cases := []struct {
		recovering, paused bool
		want               *bool
	}{
		{true, false, boolPtr(true)},
		{true, true, nil},
		{false, true, boolPtr(false)},
		{false, false, nil},
	}
	for _, c := range cases {
		lease := map[string]string{}
		if c.recovering {
			lease[names.Recovery] = `{"user":"u","reason":"r","usedSeconds":0,"limitSeconds":7200}`
		}
		p := Decide(Observed{Now: now, Lease: lease, Paused: c.paused}, names)
		if (p.Pause == nil) != (c.want == nil) || (p.Pause != nil && *p.Pause != *c.want) {
			t.Errorf("復旧中 %v・止めてある %v：%v", c.recovering, c.paused, p.Pause)
		}
	}
}

func boolPtr(b bool) *bool { return &b }

// 受け取り中があるとき、生存の印の古さと前に起こした時刻の前後で、起こすか。
func TestWakeWhenInFlightAndNotSeen(t *testing.T) {
	cases := []struct {
		name     string
		seenAgo  time.Duration // 負なら印が無い
		wokeAgo  time.Duration // 負なら起こしていない
		inFlight bool
		want     bool
	}{
		{"印が 90 秒前", 90 * time.Second, -1, true, false},
		{"印が 91 秒前", 91 * time.Second, -1, true, true},
		{"印が無い", -1, -1, true, true},
		{"印が無い・59 秒前に起こした", -1, 59 * time.Second, true, false},
		{"印が無い・60 秒前に起こした", -1, 60 * time.Second, true, true},
		{"印が無い・受け取り中が無い", -1, -1, false, false},
	}
	for _, c := range cases {
		lease := map[string]string{}
		if c.seenAgo >= 0 {
			lease[names.AgentSeen] = rfc(now.Add(-c.seenAgo))
		}
		o := Observed{Now: now, Lease: lease}
		if c.wokeAgo >= 0 {
			o.LastWakeAt = now.Add(-c.wokeAgo)
		}
		if c.inFlight {
			o.Messages = []Message{nightly(InFlight)}
		}
		if got := Decide(o, names).Wake; got != c.want {
			t.Errorf("%s：起こす %v、期待 %v", c.name, got, c.want)
		}
	}
}

// 受け取り中が無くなったとき、どんな条件で眠らせる頼みを出すか。
func TestSleepRequestAfterLastOccupancyEnds(t *testing.T) {
	ended := func(uid string, state State, at time.Duration, onEnd string) Message {
		m := nightly(state)
		m.UID, m.EndedAt, m.OnEnd = uid, now.Add(-at), onEnd
		return m
	}
	awake := map[string]string{names.AgentSeen: rfc(now.Add(-10 * time.Second))}
	with := func(k, v string) map[string]string {
		m := map[string]string{names.AgentSeen: awake[names.AgentSeen]}
		m[k] = v
		return m
	}
	cases := []struct {
		name     string
		messages []Message
		lease    map[string]string
		want     *string
	}{
		{"使い終わった", []Message{ended("a", Deleted, time.Minute, "")}, awake, ptr("a normal")},
		{"期限切れで終わった", []Message{ended("a", DeadLetter, time.Minute, "")}, awake, ptr("a normal")},
		{"取り下げだけ", []Message{ended("a", Cancelled, time.Minute, "")}, awake, nil},
		{"時間切れだけ", []Message{ended("a", Expired, time.Minute, "")}, awake, nil},
		{"最後の占有が stay", []Message{ended("a", Deleted, 2*time.Minute, ""), ended("b", Deleted, time.Minute, "stay")}, awake, nil},
		{"最後の占有が linger で、終わってから猶予の内", []Message{ended("a", Deleted, time.Minute, "linger")}, awake, nil},
		{"最後の占有が linger で、猶予を過ぎた", []Message{ended("a", Deleted, 11*time.Minute, "linger")}, awake, ptr("a normal")},
		{"前の占有が stay で最後は普通", []Message{ended("a", Deleted, time.Minute, ""), ended("b", Deleted, 2*time.Minute, "stay")}, awake, ptr("a normal")},
		{"もう頼んだ", []Message{ended("a", Deleted, time.Minute, "")}, with(names.SleepRequest, "a normal"), nil},
		{"もう答えた", []Message{ended("a", Deleted, time.Minute, "")}, with(names.SleepAnswer, "a sleeping"), nil},
		{"前の占有に答えた後に終わった", []Message{ended("b", Deleted, time.Minute, "")}, with(names.SleepAnswer, "a sleeping"), ptr("b normal")},
		{"眠っている", []Message{ended("a", Deleted, time.Minute, "")}, map[string]string{}, nil},
		{"復旧中", []Message{ended("a", Deleted, time.Minute, "")}, with(names.Recovery, "{}"), nil},
		{"受け取り中がある", []Message{ended("a", Deleted, time.Minute, ""), nightly(InFlight)}, awake, nil},
		{"次の占有が待っている（受け取られる前）", []Message{ended("a", Deleted, time.Minute, ""), nightly(Queued)}, awake, nil},
	}
	for _, c := range cases {
		p := Decide(Observed{Now: now, Messages: c.messages, Lease: c.lease, Linger: 10 * time.Minute}, names)
		got, changed := p.Annotations[names.SleepRequest]
		if c.want == nil && changed {
			t.Errorf("%s：頼みを出さないはずが %v", c.name, got)
		}
		if c.want != nil && (got == nil || *got != *c.want) {
			t.Errorf("%s：頼み %v、期待 %s", c.name, got, *c.want)
		}
	}
}

// 係が出した頼みに常駐がまだ答えないうちに次の占有が来たら、頼みを取り下げるか。ほかの者の頼みは消さないか。
func TestSleepRequestWithdrawnWhenNextOccupancyComes(t *testing.T) {
	prev := nightly(Deleted)
	prev.UID, prev.EndedAt = "a", now.Add(-time.Minute)
	lease := func(request string) map[string]string {
		return map[string]string{names.AgentSeen: rfc(now.Add(-10 * time.Second)), names.SleepRequest: request}
	}
	cases := []struct {
		name     string
		messages []Message
		request  string
		withdraw bool
	}{
		{"次が受け取り中", []Message{prev, nightly(InFlight)}, "a normal", true},
		{"次が待ち", []Message{prev, nightly(Queued)}, "a normal", true},
		{"次が無い", []Message{prev}, "a normal", false},
		{"Slack の頼み（ID が要求の uid でない）", []Message{prev, nightly(InFlight)}, "slack-1798 normal", false},
	}
	for _, c := range cases {
		p := Decide(Observed{Now: now, Messages: c.messages, Lease: lease(c.request)}, names)
		got, changed := p.Annotations[names.SleepRequest]
		if c.withdraw && (!changed || got != nil) {
			t.Errorf("%s：頼みを取り下げるはずが %v（変える %v）", c.name, got, changed)
		}
		if !c.withdraw && changed {
			t.Errorf("%s：頼みを変えないはずが %v", c.name, got)
		}
	}
}
