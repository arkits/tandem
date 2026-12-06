// SPDX-License-Identifier: AGPL-3.0-or-later

package main

import (
	"fmt"
	"os"
	"sync"
	"time"
)

// fake serves sample conversations so the UI can be built without a phone.
// TANDEM_GM_FAKE_PAIRED=1 starts already paired.
type fake struct {
	mu   sync.Mutex
	msgs map[string][]Message
	next int
}

var fakeMe = Participant{ID: "me", Name: "You", Number: "+14155550100", IsMe: true}
var fakeMaya = Participant{ID: "p1", Name: "Maya Patel", Number: "+14155550101"}
var fakeLeo = Participant{ID: "p2", Name: "Leo Martins", Number: "+14155550102"}
var fakeSam = Participant{ID: "p4", Name: "Sam Okafor", Number: "+14155550104"}

func newFake() *fake {
	now := time.Now().UnixMilli()
	min := int64(60_000)
	f := &fake{msgs: map[string][]Message{}}
	add := func(conv string, ago int64, from Participant, text string) {
		f.next++
		f.msgs[conv] = append(f.msgs[conv], Message{
			ID: fmt.Sprint(f.next), Conv: conv, TS: now - ago*min, FromMe: from.IsMe,
			Sender: from.Number, SenderName: from.Name, Text: text, Status: 1,
		})
	}
	add("101", 600, fakeMaya, "Did you book the gym slot?")
	add("101", 590, fakeMe, "Yep, 7pm Thursday 🧗")
	add("101", 9, fakeMaya, "Sent you the beta video, check it out")
	add("102", 1500, fakeLeo, "Who's in for climbing Saturday?")
	add("102", 1490, fakeSam, "Me! Bringing the rope")
	add("102", 1480, fakeMe, "Count me in")
	add("102", 20, fakeLeo, "Meet at 9 at the trailhead")
	if os.Getenv("TANDEM_GM_FAKE_PAIRED") != "" {
		go f.connected()
	} else {
		status("logged_out", "")
	}
	return f
}

func (f *fake) conversations() []Conversation {
	return []Conversation{
		{ID: "101", Name: "Maya Patel", RCS: true, Unread: true, Participants: []Participant{fakeMe, fakeMaya}},
		{ID: "102", Name: "Climbing crew", IsGroup: true, RCS: true, Participants: []Participant{fakeMe, fakeLeo, fakeSam}},
	}
}

func (f *fake) connected() {
	status("connected", "")
	f.mu.Lock()
	defer f.mu.Unlock()
	for _, c := range f.conversations() {
		msgs := f.msgs[c.ID]
		c.LastTS = msgs[len(msgs)-1].TS
		c.LatestText = msgs[len(msgs)-1].Text
		c.LatestFromMe = msgs[len(msgs)-1].FromMe
		emit("conversation", map[string]any{"conversation": c})
	}
	emit("conversations_done", map[string]any{"req": ""})
	go func() {
		time.Sleep(10 * time.Second)
		f.mu.Lock()
		f.next++
		m := Message{ID: fmt.Sprint(f.next), Conv: "102", TS: time.Now().UnixMilli(), Sender: fakeSam.Number, SenderName: fakeSam.Name, Text: "Running a bit late, save me a spot", Status: 100}
		f.msgs["102"] = append(f.msgs["102"], m)
		f.mu.Unlock()
		emit("message", map[string]any{"message": m, "old": false})
	}()
}

func (f *fake) run(c Command) {
	switch c.Cmd {
	case "login":
		status("pairing", "")
		emit("qr", map[string]any{"url": "https://support.google.com/messages/?p=web_computer#?c=tandem-fake-pairing"})
		time.Sleep(4 * time.Second)
		f.connected()
	case "login_google":
		status("pairing", "")
		time.Sleep(2 * time.Second)
		emit("emoji", map[string]any{"emoji": "🦊"})
		time.Sleep(5 * time.Second)
		f.connected()
	case "conversations":
		f.connected()
	case "messages":
		f.mu.Lock()
		msgs := append([]Message(nil), f.msgs[c.Conv]...)
		f.mu.Unlock()
		emit("messages", map[string]any{"req": c.Req, "conv": c.Conv, "messages": msgs, "cursor": nil})
	case "send", "send_new":
		conv := c.Conv
		if conv == "" {
			conv = "101"
		}
		f.mu.Lock()
		f.next++
		m := Message{ID: fmt.Sprint(f.next), Conv: conv, TS: time.Now().UnixMilli(), FromMe: true, Sender: fakeMe.Number, Text: c.Text, Status: 1}
		f.msgs[conv] = append(f.msgs[conv], m)
		f.mu.Unlock()
		emit("sent", map[string]any{"req": c.Req, "conv": conv})
		emit("message", map[string]any{"message": m, "old": false})
	case "logout":
		status("logged_out", "")
	}
}
