package weixin

import (
	"bytes"
	"encoding/json"
	"strconv"
	"strings"
)

const (
	DefaultBaseURL    = "https://ilinkai.weixin.qq.com"
	DefaultCDNBaseURL = "https://novac2c.cdn.weixin.qq.com/c2c"
	DefaultBotType    = "3"
	ILinkAppID        = "bot"

	StaleTokenErrCode = -14

	MessageTypeNone = 0
	MessageTypeUser = 1
	MessageTypeBot  = 2

	MessageItemTypeNone  = 0
	MessageItemTypeText  = 1
	MessageItemTypeImage = 2
	MessageItemTypeVoice = 3
	MessageItemTypeFile  = 4
	MessageItemTypeVideo = 5

	MessageStateNew        = 0
	MessageStateGenerating = 1
	MessageStateFinish     = 2

	UploadMediaTypeImage = 1
	UploadMediaTypeVideo = 2
	UploadMediaTypeFile  = 3
	UploadMediaTypeVoice = 4

	TypingStatusTyping = 1
	TypingStatusCancel = 2
)

// BaseInfo is attached to every outgoing iLink CGI request.
type BaseInfo struct {
	ChannelVersion string `json:"channel_version,omitempty"`
	BotAgent       string `json:"bot_agent,omitempty"`
}

type QRCodeResponse struct {
	QRCode           string `json:"qrcode"`
	QRCodeImgContent string `json:"qrcode_img_content"`
}

type QRStatusResponse struct {
	Status       string `json:"status"`
	BotToken     string `json:"bot_token,omitempty"`
	ILinkBotID   string `json:"ilink_bot_id,omitempty"`
	BaseURL      string `json:"baseurl,omitempty"`
	ILinkUserID  string `json:"ilink_user_id,omitempty"`
	RedirectHost string `json:"redirect_host,omitempty"`
}

type GetUpdatesReq struct {
	GetUpdatesBuf string    `json:"get_updates_buf"`
	BaseInfo      *BaseInfo `json:"base_info,omitempty"`
}

type GetUpdatesResp struct {
	Ret                  *int            `json:"ret,omitempty"`
	Errcode              *int            `json:"errcode,omitempty"`
	Errmsg               string          `json:"errmsg,omitempty"`
	Msgs                 []WeixinMessage `json:"msgs,omitempty"`
	SyncBuf              string          `json:"sync_buf,omitempty"`
	GetUpdatesBuf        string          `json:"get_updates_buf,omitempty"`
	LongpollingTimeoutMs int             `json:"longpolling_timeout_ms,omitempty"`
}

type SendMessageReq struct {
	Msg      *WeixinMessage `json:"msg,omitempty"`
	BaseInfo *BaseInfo      `json:"base_info,omitempty"`
}

type SendMessageResp struct {
	MessageID string `json:"message_id,omitempty"`
	Ret       *int   `json:"ret,omitempty"`
	Errmsg    string `json:"errmsg,omitempty"`
}

type GetConfigReq struct {
	ILinkUserID  string    `json:"ilink_user_id"`
	ContextToken string    `json:"context_token,omitempty"`
	BaseInfo     *BaseInfo `json:"base_info,omitempty"`
}

type GetConfigResp struct {
	Ret          *int   `json:"ret,omitempty"`
	Errmsg       string `json:"errmsg,omitempty"`
	TypingTicket string `json:"typing_ticket,omitempty"`
}

type SendTypingReq struct {
	ILinkUserID  string    `json:"ilink_user_id,omitempty"`
	TypingTicket string    `json:"typing_ticket,omitempty"`
	Status       int       `json:"status,omitempty"`
	BaseInfo     *BaseInfo `json:"base_info,omitempty"`
}

type NotifyResp struct {
	Ret    *int   `json:"ret,omitempty"`
	Errmsg string `json:"errmsg,omitempty"`
}

type GetUploadUrlReq struct {
	Filekey         string    `json:"filekey,omitempty"`
	MediaType       int       `json:"media_type,omitempty"`
	ToUserID        string    `json:"to_user_id,omitempty"`
	RawSize         int       `json:"rawsize,omitempty"`
	RawFileMD5      string    `json:"rawfilemd5,omitempty"`
	FileSize        int       `json:"filesize,omitempty"`
	ThumbRawSize    int       `json:"thumb_rawsize,omitempty"`
	ThumbRawFileMD5 string    `json:"thumb_rawfilemd5,omitempty"`
	ThumbFileSize   int       `json:"thumb_filesize,omitempty"`
	NoNeedThumb     bool      `json:"no_need_thumb,omitempty"`
	AESKey          string    `json:"aeskey,omitempty"`
	BaseInfo        *BaseInfo `json:"base_info,omitempty"`
}

type GetUploadUrlResp struct {
	UploadParam      string `json:"upload_param,omitempty"`
	ThumbUploadParam string `json:"thumb_upload_param,omitempty"`
	UploadFullURL    string `json:"upload_full_url,omitempty"`
}

type WeixinMessage struct {
	Seq          int64         `json:"seq,omitempty"`
	MessageID    string        `json:"message_id,omitempty"`
	FromUserID   string        `json:"from_user_id,omitempty"`
	ToUserID     string        `json:"to_user_id,omitempty"`
	ClientID     string        `json:"client_id,omitempty"`
	CreateTimeMs int64         `json:"create_time_ms,omitempty"`
	UpdateTimeMs int64         `json:"update_time_ms,omitempty"`
	DeleteTimeMs int64         `json:"delete_time_ms,omitempty"`
	SessionID    string        `json:"session_id,omitempty"`
	GroupID      string        `json:"group_id,omitempty"`
	MessageType  int           `json:"message_type,omitempty"`
	MessageState int           `json:"message_state,omitempty"`
	ItemList     []MessageItem `json:"item_list,omitempty"`
	ContextToken string        `json:"context_token,omitempty"`
	RunID        string        `json:"run_id,omitempty"`
}

type MessageItem struct {
	Type         int         `json:"type,omitempty"`
	CreateTimeMs int64       `json:"create_time_ms,omitempty"`
	UpdateTimeMs int64       `json:"update_time_ms,omitempty"`
	IsCompleted  bool        `json:"is_completed,omitempty"`
	MsgID        string      `json:"msg_id,omitempty"`
	RefMsg       *RefMessage `json:"ref_msg,omitempty"`
	TextItem     *TextItem   `json:"text_item,omitempty"`
	ImageItem    *ImageItem  `json:"image_item,omitempty"`
	VoiceItem    *VoiceItem  `json:"voice_item,omitempty"`
	FileItem     *FileItem   `json:"file_item,omitempty"`
	VideoItem    *VideoItem  `json:"video_item,omitempty"`
}

type TextItem struct {
	Text string `json:"text,omitempty"`
}

type CDNMedia struct {
	EncryptQueryParam string `json:"encrypt_query_param,omitempty"`
	AESKey            string `json:"aes_key,omitempty"`
	EncryptType       int    `json:"encrypt_type,omitempty"`
	FullURL           string `json:"full_url,omitempty"`
}

type ImageItem struct {
	Media       *CDNMedia `json:"media,omitempty"`
	ThumbMedia  *CDNMedia `json:"thumb_media,omitempty"`
	AESKey      string    `json:"aeskey,omitempty"`
	URL         string    `json:"url,omitempty"`
	MidSize     int       `json:"mid_size,omitempty"`
	ThumbSize   int       `json:"thumb_size,omitempty"`
	ThumbHeight int       `json:"thumb_height,omitempty"`
	ThumbWidth  int       `json:"thumb_width,omitempty"`
	HDSize      int       `json:"hd_size,omitempty"`
}

type VoiceItem struct {
	Media         *CDNMedia `json:"media,omitempty"`
	EncodeType    int       `json:"encode_type,omitempty"`
	BitsPerSample int       `json:"bits_per_sample,omitempty"`
	SampleRate    int       `json:"sample_rate,omitempty"`
	Playtime      int       `json:"playtime,omitempty"`
	Text          string    `json:"text,omitempty"`
}

type FileItem struct {
	Media    *CDNMedia `json:"media,omitempty"`
	FileName string    `json:"file_name,omitempty"`
	MD5      string    `json:"md5,omitempty"`
	Len      string    `json:"len,omitempty"`
}

type VideoItem struct {
	Media       *CDNMedia `json:"media,omitempty"`
	VideoSize   int       `json:"video_size,omitempty"`
	PlayLength  int       `json:"play_length,omitempty"`
	VideoMD5    string    `json:"video_md5,omitempty"`
	ThumbMedia  *CDNMedia `json:"thumb_media,omitempty"`
	ThumbSize   int       `json:"thumb_size,omitempty"`
	ThumbHeight int       `json:"thumb_height,omitempty"`
	ThumbWidth  int       `json:"thumb_width,omitempty"`
}

type RefMessage struct {
	MessageItem *MessageItem `json:"message_item,omitempty"`
	Title       string       `json:"title,omitempty"`
	SvrID       string       `json:"svr_id,omitempty"`
	PartialText *PartialText `json:"partial_text,omitempty"`
}

type PartialText struct {
	Start      string `json:"start,omitempty"`
	End        string `json:"end,omitempty"`
	StartIndex int    `json:"startindex,omitempty"`
	EndIndex   int    `json:"endindex,omitempty"`
	QuoteMD5   string `json:"quotemd5,omitempty"`
}

// buildClientVersion encodes semantic version "major.minor.patch" into 0x00MMNNPP.
func buildClientVersion(version string) uint32 {
	parts := strings.Split(strings.TrimPrefix(strings.TrimSpace(version), "v"), ".")
	var major, minor, patch uint32
	if len(parts) > 0 {
		if n, err := strconv.Atoi(digitsPrefix(parts[0])); err == nil && n >= 0 {
			major = uint32(n) & 0xff
		}
	}
	if len(parts) > 1 {
		if n, err := strconv.Atoi(digitsPrefix(parts[1])); err == nil && n >= 0 {
			minor = uint32(n) & 0xff
		}
	}
	if len(parts) > 2 {
		if n, err := strconv.Atoi(digitsPrefix(parts[2])); err == nil && n >= 0 {
			patch = uint32(n) & 0xff
		}
	}
	return (major << 16) | (minor << 8) | patch
}

func digitsPrefix(s string) string {
	for i := 0; i < len(s); i++ {
		if s[i] < '0' || s[i] > '9' {
			return s[:i]
		}
	}
	return s
}

// quoteLosslessIDFields quotes bare uint64/int64 JSON values for known ID fields
// ("message_id", "msg_id", "svr_id") before json.Unmarshal so large numeric IDs
// are always decoded losslessly into string fields.
func quoteLosslessIDFields(raw []byte) []byte {
	var out bytes.Buffer
	out.Grow(len(raw) + 32)
	i := 0
	for i < len(raw) {
		if raw[i] != '"' {
			out.WriteByte(raw[i])
			i++
			continue
		}
		strStart := i
		i++
		escaped := false
		for i < len(raw) {
			ch := raw[i]
			i++
			if escaped {
				escaped = false
			} else if ch == '\\' {
				escaped = true
			} else if ch == '"' {
				break
			}
		}
		strToken := raw[strStart:i]
		out.Write(strToken)

		cursor := i
		for cursor < len(raw) && isJSONSpace(raw[cursor]) {
			cursor++
		}
		if cursor >= len(raw) || raw[cursor] != ':' {
			continue
		}
		var key string
		if err := json.Unmarshal(strToken, &key); err != nil {
			continue
		}
		switch key {
		case "message_id", "msg_id", "svr_id":
		default:
			continue
		}
		out.Write(raw[i : cursor+1])
		cursor++
		for cursor < len(raw) && isJSONSpace(raw[cursor]) {
			out.WriteByte(raw[cursor])
			cursor++
		}
		numStart := cursor
		if cursor < len(raw) && raw[cursor] == '-' {
			cursor++
		}
		for cursor < len(raw) && raw[cursor] >= '0' && raw[cursor] <= '9' {
			cursor++
		}
		if cursor > numStart && !(cursor == numStart+1 && raw[numStart] == '-') {
			out.WriteByte('"')
			out.Write(raw[numStart:cursor])
			out.WriteByte('"')
			i = cursor
		} else {
			i = numStart
		}
	}
	return out.Bytes()
}

func isJSONSpace(b byte) bool {
	return b == ' ' || b == '\t' || b == '\r' || b == '\n'
}
