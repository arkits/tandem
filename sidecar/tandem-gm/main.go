// tandem-gm links Tandem to Google Messages for web, so RCS chats show up next
// to SMS. It wraps libgm from mautrix-gmessages and talks newline-delimited JSON
// over stdin/stdout. Tandem starts it as a child process.
//
// SPDX-License-Identifier: AGPL-3.0-or-later
//
// Commands (stdin), each {"cmd": ..., "req": optional id}:
//
//	login                                start QR pairing
//	login_google {cookies}               pair through the Google account the
//	                                     cookies belong to (emoji confirmation)
//	conversations {count}                list inbox conversations
//	messages {conv, count, cursor?}      page a conversation, newest first
//	send {conv, text}                    send into an existing conversation
//	send_new {numbers, text}             find or create a conversation, then send
//	mark_read {conv, msg}
//	logout                               unpair and forget the session
//
// Events (stdout), each {"ev": ...}: status, qr, emoji, conversation,
// conversations_done, message, messages, sent, error.
package main

import (
	"bufio"
	"context"
	"encoding/json"
	"errors"
	"flag"
	"fmt"
	"io"
	"math/rand/v2"
	"os"
	"strings"
	"sync"
	"time"

	"github.com/rs/zerolog"
	"go.mau.fi/util/exhttp"

	"go.mau.fi/mautrix-gmessages/pkg/libgm"
	"go.mau.fi/mautrix-gmessages/pkg/libgm/events"
	"go.mau.fi/mautrix-gmessages/pkg/libgm/gmproto"
)

// ---------------------------------------------------------------- output

var outMu sync.Mutex
var out = json.NewEncoder(os.Stdout)

func emit(ev string, fields map[string]any) {
	if fields == nil {
		fields = map[string]any{}
	}
	fields["ev"] = ev
	outMu.Lock()
	defer outMu.Unlock()
	_ = out.Encode(fields)
}

func status(state string, detail string) {
	emit("status", map[string]any{"state": state, "detail": detail})
}

// ---------------------------------------------------------------- wire types

type Participant struct {
	ID     string `json:"id"`
	Name   string `json:"name"`
	Number string `json:"number"`
	IsMe   bool   `json:"is_me"`
}

type Conversation struct {
	ID           string        `json:"id"`
	Name         string        `json:"name"`
	IsGroup      bool          `json:"is_group"`
	RCS          bool          `json:"rcs"`
	Unread       bool          `json:"unread"`
	LastTS       int64         `json:"last_ts"`
	LatestText   string        `json:"latest_text"`
	LatestFromMe bool          `json:"latest_from_me"`
	Participants []Participant `json:"participants"`
}

type Media struct {
	Mime      string `json:"mime"`
	Name      string `json:"name"`
	Thumbnail []byte `json:"thumbnail,omitempty"` // base64 in JSON
}

type Message struct {
	ID         string  `json:"id"`
	Conv       string  `json:"conv"`
	TS         int64   `json:"ts"` // milliseconds
	FromMe     bool    `json:"from_me"`
	Sender     string  `json:"sender"`
	SenderName string  `json:"sender_name"`
	Text       string  `json:"text"`
	Status     int32   `json:"status"`
	Failed     bool    `json:"failed"`
	Media      []Media `json:"media,omitempty"`
}

type Cursor struct {
	ID string `json:"id"`
	TS int64  `json:"ts"`
}

type Command struct {
	Cmd     string            `json:"cmd"`
	Req     string            `json:"req"`
	Count   int64             `json:"count"`
	Conv    string            `json:"conv"`
	Msg     string            `json:"msg"`
	Text    string            `json:"text"`
	Numbers []string          `json:"numbers"`
	Cursor  *Cursor           `json:"cursor"`
	Cookies map[string]string `json:"cookies"`
}

// ---------------------------------------------------------------- state

type Bridge struct {
	log         zerolog.Logger
	sessionPath string

	mu    sync.Mutex
	cli   *libgm.Client
	auth  *libgm.AuthData
	convs map[string]*gmproto.Conversation
	sims  map[string]*gmproto.SIMCard // by outgoing participant id

	loginCancel context.CancelFunc
}

func (b *Bridge) client() *libgm.Client {
	b.mu.Lock()
	defer b.mu.Unlock()
	return b.cli
}

func (b *Bridge) saveSession() {
	b.mu.Lock()
	auth := b.auth
	b.mu.Unlock()
	if auth == nil {
		return
	}
	data, err := json.Marshal(auth)
	if err != nil {
		b.log.Err(err).Msg("marshal session")
		return
	}
	tmp := b.sessionPath + ".tmp"
	if err := os.WriteFile(tmp, data, 0o600); err != nil {
		b.log.Err(err).Msg("write session")
		return
	}
	_ = os.Rename(tmp, b.sessionPath)
}

func (b *Bridge) forget(detail string) {
	b.mu.Lock()
	if b.cli != nil {
		b.cli.Disconnect()
	}
	b.cli, b.auth = nil, nil
	b.convs = map[string]*gmproto.Conversation{}
	b.mu.Unlock()
	_ = os.Remove(b.sessionPath)
	status("logged_out", detail)
}

// connect starts long polling with a saved session.
func (b *Bridge) connect(auth *libgm.AuthData) {
	cli := libgm.NewClient(auth, nil, b.log.With().Str("component", "libgm").Logger(), exhttp.SensibleClientSettings)
	cli.SetEventHandler(b.handleEvent)
	b.mu.Lock()
	b.cli, b.auth = cli, auth
	b.mu.Unlock()
	status("connecting", "")
	ctx := context.Background()
	if err := cli.FetchConfig(ctx); err != nil {
		b.log.Warn().Err(err).Msg("fetch config")
	}
	if err := cli.Connect(ctx); err != nil {
		var re *events.RequestError
		if errors.As(err, &re) || strings.Contains(err.Error(), "401") {
			b.forget("Google Messages signed this computer out. Pair again.")
			return
		}
		status("error", err.Error())
	}
}

func (b *Bridge) handleEvent(raw any) {
	switch evt := raw.(type) {
	case *events.ClientReady:
		status("connected", "")
		b.saveSession() // keeps refreshed Google cookies
		for _, c := range evt.Conversations {
			b.emitConversation(c)
		}
		emit("conversations_done", map[string]any{"req": ""})
	case *gmproto.Conversation:
		b.emitConversation(evt)
	case *libgm.WrappedMessage:
		msg := evt.Message
		old := evt.IsOld
		go func() {
			emit("message", map[string]any{"message": b.convertMessage(msg, true), "old": old})
		}()
	case *gmproto.Settings:
		b.mu.Lock()
		for _, sim := range evt.GetSIMCards() {
			if id := sim.GetSIMParticipant().GetID(); id != "" {
				b.sims[id] = sim
			}
		}
		b.mu.Unlock()
	case *events.AuthTokenRefreshed:
		b.saveSession()
	case *events.PhoneNotResponding:
		status("phone_offline", "Your phone isn't responding. Check that it's online.")
	case *events.PhoneRespondingAgain, *events.ListenRecovered:
		status("connected", "")
	case *events.ListenTemporaryError:
		status("reconnecting", evt.Error.Error())
	case *events.ListenFatalError:
		status("error", evt.Error.Error())
	case *events.PingFailed:
		if errors.Is(evt.Error, events.ErrRequestedEntityNotFound) {
			b.forget("This computer was unpaired from Google Messages.")
		}
	case *gmproto.RevokePairData:
		b.forget("This computer was unpaired from Google Messages.")
	case *events.GaiaLoggedOut:
		b.forget("Signed out of Google Messages.")
	}
}

// ---------------------------------------------------------------- conversion

func (b *Bridge) emitConversation(c *gmproto.Conversation) {
	b.mu.Lock()
	b.convs[c.GetConversationID()] = c
	b.mu.Unlock()
	emit("conversation", map[string]any{"conversation": convertConversation(c)})
}

func convertConversation(c *gmproto.Conversation) Conversation {
	out := Conversation{
		ID:      c.GetConversationID(),
		Name:    c.GetName(),
		IsGroup: c.GetIsGroupChat(),
		RCS:     c.GetType() == gmproto.ConversationType_RCS,
		Unread:  c.GetUnread(),
		LastTS:  c.GetLastMessageTimestamp() / 1000,

		LatestText:   c.GetLatestMessage().GetDisplayContent(),
		LatestFromMe: c.GetLatestMessage().GetFromMe() != 0,
	}
	for _, p := range c.GetParticipants() {
		out.Participants = append(out.Participants, Participant{
			ID:     p.GetID().GetParticipantID(),
			Name:   p.GetFullName(),
			Number: p.GetID().GetNumber(),
			IsMe:   p.GetIsMe(),
		})
	}
	return out
}

func (b *Bridge) participant(convID, participantID string) *gmproto.Participant {
	b.mu.Lock()
	defer b.mu.Unlock()
	for _, p := range b.convs[convID].GetParticipants() {
		if p.GetID().GetParticipantID() == participantID {
			return p
		}
	}
	return nil
}

func (b *Bridge) convertMessage(m *gmproto.Message, withMedia bool) Message {
	st := m.GetMessageStatus().GetStatus()
	out := Message{
		ID:     m.GetMessageID(),
		Conv:   m.GetConversationID(),
		TS:     m.GetTimestamp() / 1000,
		FromMe: st < 100 && st != gmproto.MessageStatusType_STATUS_UNKNOWN,
		Status: int32(st),
	}
	switch st {
	case gmproto.MessageStatusType_OUTGOING_FAILED_GENERIC,
		gmproto.MessageStatusType_OUTGOING_FAILED_EMERGENCY_NUMBER,
		gmproto.MessageStatusType_OUTGOING_FAILED_TOO_LARGE,
		gmproto.MessageStatusType_OUTGOING_FAILED_RECIPIENT_LOST_RCS,
		gmproto.MessageStatusType_OUTGOING_FAILED_NO_RETRY_NO_FALLBACK,
		gmproto.MessageStatusType_OUTGOING_CANCELED:
		out.Failed = true
	}
	sender := m.GetSenderParticipant()
	if sender == nil {
		sender = b.participant(out.Conv, m.GetParticipantID())
	}
	if sender != nil {
		out.Sender = sender.GetID().GetNumber()
		out.SenderName = sender.GetFullName()
		if sender.GetIsMe() {
			out.FromMe = true
		}
	}
	var text []string
	for _, info := range m.GetMessageInfo() {
		switch d := info.GetData().(type) {
		case *gmproto.MessageInfo_MessageContent:
			text = append(text, d.MessageContent.GetContent())
		case *gmproto.MessageInfo_MediaContent:
			out.Media = append(out.Media, b.convertMedia(d.MediaContent, withMedia))
		case *gmproto.MessageInfo_LocationContent:
			text = append(text, d.LocationContent.GetMessageContent().GetContent())
		}
	}
	out.Text = strings.TrimSpace(strings.Join(text, "\n"))
	return out
}

const maxInlineImage = 1 << 20

func (b *Bridge) convertMedia(mc *gmproto.MediaContent, download bool) Media {
	media := Media{Mime: mc.GetMimeType(), Name: mc.GetMediaName()}
	cli := b.client()
	if !download || cli == nil || !strings.HasPrefix(media.Mime, "image/") {
		return media
	}
	id, key := mc.GetThumbnailMediaID(), mc.GetThumbnailDecryptionKey()
	if id == "" && mc.GetSize() <= maxInlineImage {
		id, key = mc.GetMediaID(), mc.GetDecryptionKey()
	}
	if id == "" || len(key) == 0 {
		return media
	}
	ctx, cancel := context.WithTimeout(context.Background(), 20*time.Second)
	defer cancel()
	rc, err := cli.DownloadMedia(ctx, id, key)
	if err != nil {
		b.log.Debug().Err(err).Msg("download thumbnail")
		return media
	}
	defer rc.Close()
	data, err := io.ReadAll(io.LimitReader(rc, 4*maxInlineImage))
	if err == nil {
		media.Thumbnail = data
	}
	return media
}

// ---------------------------------------------------------------- commands

func (b *Bridge) login(req string) {
	b.mu.Lock()
	if b.loginCancel != nil {
		b.loginCancel()
	}
	if b.cli != nil {
		b.cli.Disconnect()
		b.cli = nil
	}
	ctx, cancel := context.WithCancel(context.Background())
	b.loginCancel = cancel
	b.mu.Unlock()
	defer cancel()

	auth := libgm.NewAuthData()
	cli := libgm.NewClient(auth, nil, b.log.With().Str("component", "libgm-pair").Logger(), exhttp.SensibleClientSettings)
	cli.SetEventHandler(func(evt any) {})
	paired := make(chan *gmproto.PairedData, 1)
	cb := func(data *gmproto.PairedData) { paired <- data }
	cli.PairCallback.Store(&cb)
	status("pairing", "")
	if err := cli.FetchConfig(ctx); err != nil {
		emit("error", map[string]any{"req": req, "error": "Couldn't reach Google Messages: " + err.Error()})
		status("logged_out", "")
		return
	}
	qr, err := cli.StartLogin(ctx)
	if err != nil {
		emit("error", map[string]any{"req": req, "error": "Couldn't start pairing: " + err.Error()})
		status("logged_out", "")
		return
	}
	emit("qr", map[string]any{"url": qr})
	for attempts := 6; ; {
		select {
		case <-paired:
			cli.Disconnect()
			b.mu.Lock()
			b.auth = auth
			b.mu.Unlock()
			b.saveSession()
			// Give the phone a moment to store the pairing before reconnecting,
			// or it won't recognise the session.
			time.Sleep(2 * time.Second)
			b.connect(auth)
			return
		case <-time.After(30 * time.Second):
			attempts--
			if attempts <= 0 {
				cli.Disconnect()
				status("logged_out", "The QR code expired. Try again.")
				return
			}
			qr, err = cli.RefreshPhoneRelay()
			if err != nil {
				cli.Disconnect()
				status("logged_out", "Couldn't refresh the QR code: "+err.Error())
				return
			}
			emit("qr", map[string]any{"url": qr})
		case <-ctx.Done():
			cli.Disconnect()
			return
		}
	}
}

// loginGoogle pairs with the phone through the user's Google account. Newer
// Google Messages builds only offer this: the phone shows three emoji and the
// user taps the one Tandem displays.
func (b *Bridge) loginGoogle(req string, cookies map[string]string) {
	b.mu.Lock()
	if b.loginCancel != nil {
		b.loginCancel()
	}
	if b.cli != nil {
		b.cli.Disconnect()
		b.cli = nil
	}
	ctx, cancel := context.WithCancel(context.Background())
	b.loginCancel = cancel
	b.mu.Unlock()
	defer cancel()

	fail := func(msg string) {
		emit("error", map[string]any{"req": req, "error": msg})
		status("logged_out", msg)
	}
	auth := libgm.NewAuthData()
	auth.SetCookies(cookies)
	cli := libgm.NewClient(auth, nil, b.log.With().Str("component", "libgm-gaia").Logger(), exhttp.SensibleClientSettings)
	cli.SetEventHandler(func(evt any) {})
	status("pairing", "")
	if err := cli.FetchConfig(ctx); err != nil {
		fail("Couldn't reach Google Messages: " + err.Error())
		return
	}
	emoji, sess, err := cli.StartGaiaPairing(ctx, ctx)
	if err != nil {
		cli.Disconnect()
		switch {
		case errors.Is(err, context.Canceled):
			return
		case errors.Is(err, libgm.ErrNoDevicesFound):
			fail("No phone with Google Messages was found on this Google account. On the phone, open Google Messages → Device pairing and sign in with the same account.")
		case errors.Is(err, libgm.ErrPairingInitTimeout):
			fail("Your phone didn't answer. Open Google Messages on it, check it's online, and try again.")
		case errors.Is(err, events.ErrCallerNoPermission):
			fail("Google refused the request for this account. Try signing in again.")
		default:
			fail("Couldn't start pairing: " + err.Error())
		}
		return
	}
	emit("emoji", map[string]any{"emoji": emoji})
	if _, err := cli.FinishGaiaPairing(ctx, sess); err != nil {
		cli.Disconnect()
		switch {
		case errors.Is(err, context.Canceled):
			_ = cli.CancelGaiaPairing(context.Background(), sess)
		case errors.Is(err, libgm.ErrIncorrectEmoji):
			fail("The wrong emoji was tapped on the phone. Try again.")
		case errors.Is(err, libgm.ErrPairingCancelled):
			fail("Pairing was cancelled on the phone.")
		case errors.Is(err, libgm.ErrPairingTimeout):
			fail("Pairing timed out. Try again.")
		default:
			fail("Pairing failed: " + err.Error())
		}
		return
	}
	cli.Disconnect()
	b.mu.Lock()
	b.auth = auth
	b.mu.Unlock()
	b.saveSession()
	time.Sleep(2 * time.Second)
	b.connect(auth)
}

func (b *Bridge) conversation(ctx context.Context, cli *libgm.Client, id string) (*gmproto.Conversation, error) {
	b.mu.Lock()
	c := b.convs[id]
	b.mu.Unlock()
	if c != nil {
		return c, nil
	}
	c, err := cli.GetConversation(ctx, id)
	if err == nil {
		b.mu.Lock()
		b.convs[id] = c
		b.mu.Unlock()
	}
	return c, err
}

func (b *Bridge) sendText(ctx context.Context, cli *libgm.Client, conv *gmproto.Conversation, text string) error {
	b.mu.Lock()
	sim := b.sims[conv.GetDefaultOutgoingID()]
	b.mu.Unlock()
	tmp := fmt.Sprintf("tmp_%012d", rand.Int64N(1_000_000_000_000))
	req := &gmproto.SendMessageRequest{
		ConversationID: conv.GetConversationID(),
		MessagePayload: &gmproto.MessagePayload{
			TmpID:          tmp,
			ConversationID: conv.GetConversationID(),
			ParticipantID:  conv.GetDefaultOutgoingID(),
			TmpID2:         tmp,
			MessageInfo: []*gmproto.MessageInfo{{
				Data: &gmproto.MessageInfo_MessageContent{MessageContent: &gmproto.MessageContent{Content: text}},
			}},
		},
		SIMPayload: sim.GetSIMData().GetSIMPayload(),
		TmpID:      tmp,
	}
	resp, err := cli.SendMessage(ctx, req)
	if err != nil {
		return err
	}
	if resp.GetStatus() != gmproto.SendMessageResponse_SUCCESS {
		return fmt.Errorf("Google Messages rejected the message (%s)", resp.GetStatus())
	}
	return nil
}

func (b *Bridge) run(c Command) {
	if c.Cmd == "login" {
		b.login(c.Req)
		return
	}
	if c.Cmd == "login_google" {
		b.loginGoogle(c.Req, c.Cookies)
		return
	}
	if c.Cmd == "cancel_login" {
		b.mu.Lock()
		if b.loginCancel != nil {
			b.loginCancel()
		}
		b.mu.Unlock()
		status("logged_out", "")
		return
	}
	cli := b.client()
	if cli == nil {
		emit("error", map[string]any{"req": c.Req, "error": "Google Messages isn't linked"})
		return
	}
	ctx, cancel := context.WithTimeout(context.Background(), 60*time.Second)
	defer cancel()
	fail := func(err error) {
		emit("error", map[string]any{"req": c.Req, "cmd": c.Cmd, "conv": c.Conv, "error": err.Error()})
	}
	switch c.Cmd {
	case "conversations":
		count := c.Count
		if count <= 0 {
			count = 100
		}
		resp, err := cli.ListConversations(ctx, &gmproto.ListConversationsRequest{
			Count:  count,
			Folder: gmproto.ListConversationsRequest_INBOX,
		})
		if err != nil {
			fail(err)
			return
		}
		for _, conv := range resp.GetConversations() {
			b.emitConversation(conv)
		}
		emit("conversations_done", map[string]any{"req": c.Req})
	case "messages":
		count := c.Count
		if count <= 0 {
			count = 50
		}
		var cursor *gmproto.Cursor
		if c.Cursor != nil {
			cursor = &gmproto.Cursor{LastItemID: c.Cursor.ID, LastItemTimestamp: c.Cursor.TS}
		}
		if _, err := b.conversation(ctx, cli, c.Conv); err != nil {
			b.log.Debug().Err(err).Msg("get conversation")
		}
		resp, err := cli.FetchMessages(ctx, c.Conv, count, cursor)
		if err != nil {
			fail(err)
			return
		}
		msgs := make([]Message, 0, len(resp.GetMessages()))
		for _, m := range resp.GetMessages() {
			msgs = append(msgs, b.convertMessage(m, true))
		}
		var next *Cursor
		if cur := resp.GetCursor(); cur != nil && cur.GetLastItemID() != "" {
			next = &Cursor{ID: cur.GetLastItemID(), TS: cur.GetLastItemTimestamp()}
		}
		emit("messages", map[string]any{"req": c.Req, "conv": c.Conv, "messages": msgs, "cursor": next})
	case "send":
		conv, err := b.conversation(ctx, cli, c.Conv)
		if err == nil {
			err = b.sendText(ctx, cli, conv, c.Text)
		}
		if err != nil {
			fail(err)
			return
		}
		emit("sent", map[string]any{"req": c.Req, "conv": c.Conv})
	case "send_new":
		numbers := make([]*gmproto.ContactNumber, 0, len(c.Numbers))
		for _, n := range c.Numbers {
			numbers = append(numbers, &gmproto.ContactNumber{MysteriousInt: 2, Number: n, Number2: n})
		}
		resp, err := cli.GetOrCreateConversation(ctx, &gmproto.GetOrCreateConversationRequest{Numbers: numbers})
		if err == nil && resp.GetConversation() == nil {
			err = errors.New("Google Messages couldn't start that conversation")
		}
		if err != nil {
			fail(err)
			return
		}
		conv := resp.GetConversation()
		b.emitConversation(conv)
		if err := b.sendText(ctx, cli, conv, c.Text); err != nil {
			fail(err)
			return
		}
		emit("sent", map[string]any{"req": c.Req, "conv": conv.GetConversationID()})
	case "mark_read":
		if err := cli.MarkRead(ctx, c.Conv, c.Msg); err != nil {
			fail(err)
		}
	case "logout":
		if err := cli.Unpair(ctx); err != nil {
			b.log.Warn().Err(err).Msg("unpair")
		}
		b.forget("")
	default:
		fail(fmt.Errorf("unknown command %q", c.Cmd))
	}
}

func main() {
	sessionPath := flag.String("session", "gmessages-session.json", "where to keep the pairing")
	fake := flag.Bool("fake", false, "serve sample data without contacting Google (UI development)")
	verbose := flag.Bool("v", false, "debug logging to stderr")
	flag.Parse()

	level := zerolog.InfoLevel
	if *verbose {
		level = zerolog.DebugLevel
	}
	log := zerolog.New(zerolog.ConsoleWriter{Out: os.Stderr, TimeFormat: time.Stamp, NoColor: true}).Level(level).With().Timestamp().Logger()

	var handle func(Command)
	if *fake {
		f := newFake()
		handle = f.run
	} else {
		b := &Bridge{
			log:         log,
			sessionPath: *sessionPath,
			convs:       map[string]*gmproto.Conversation{},
			sims:        map[string]*gmproto.SIMCard{},
		}
		if data, err := os.ReadFile(*sessionPath); err == nil {
			auth := &libgm.AuthData{}
			if err := json.Unmarshal(data, auth); err != nil || auth.TachyonAuthToken == nil {
				status("logged_out", "")
			} else {
				go b.connect(auth)
			}
		} else {
			status("logged_out", "")
		}
		handle = b.run
	}

	scan := bufio.NewScanner(os.Stdin)
	scan.Buffer(make([]byte, 1<<20), 1<<24)
	for scan.Scan() {
		var c Command
		if err := json.Unmarshal(scan.Bytes(), &c); err != nil {
			emit("error", map[string]any{"error": "bad command: " + err.Error()})
			continue
		}
		go handle(c)
	}
	// Stdin closed: Tandem quit.
}
