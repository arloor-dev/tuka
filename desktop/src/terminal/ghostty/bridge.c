// Keep SDK-specific tagged unions, callbacks and borrowed grid references in C.
// Every handle is confined to the owning Rust Terminal under Session::grid.
#include <ghostty/vt.h>
#include <stdlib.h>
#include <string.h>

typedef struct {
  GhosttyTerminal t;
  GhosttyColorRgb defaults[256];
  GhosttyRenderState state;
  GhosttyRenderStateRowIterator rows;
  GhosttyRenderStateRowCells cells;
  GhosttyRenderStateImageIterator images;
  GhosttyKeyEncoder keys;
  GhosttyMouseEncoder mouse;
  GhosttySizeReportSize size;
  uint8_t replies[65536];
  size_t written;
  bool discard_partial;
} Vt;

extern bool tuka_decode_png(void *, const GhosttyAllocator *, const uint8_t *,
                            size_t, GhosttySysImage *);
bool vt_init(void) {
  return strcmp(ghostty_version(), GHOSTTY_VT_VERSION) == 0 &&
         !ghostty_sys_set(GHOSTTY_SYS_OPT_DECODE_PNG, tuka_decode_png);
}
static void reply(GhosttyTerminal t, void *ud, const uint8_t *data,
                  size_t len) {
  (void)t;
  Vt *v = ud;
  if (len && len <= sizeof(v->replies) - v->written) {
    memcpy(v->replies + v->written, data, len);
    v->written += len;
  }
}
static bool report(GhosttyTerminal t, void *ud, GhosttySizeReportSize *out) {
  (void)t;
  *out = ((Vt *)ud)->size;
  return true;
}
static GhosttyString version(GhosttyTerminal t, void *ud) {
  (void)t;
  (void)ud;
  static const uint8_t value[] = "ghostty " GHOSTTY_VT_VERSION;
  return (GhosttyString){value, sizeof(value) - 1};
}
void vt_free(Vt *v) {
  if (!v)
    return;
  if (v->keys)
    ghostty_key_encoder_free(v->keys);
  if (v->mouse)
    ghostty_mouse_encoder_free(v->mouse);
  if (v->images)
    ghostty_render_state_image_iterator_free(v->images);
  if (v->cells)
    ghostty_render_state_row_cells_free(v->cells);
  if (v->rows)
    ghostty_render_state_row_iterator_free(v->rows);
  if (v->state)
    ghostty_render_state_free(v->state);
  if (v->t)
    ghostty_terminal_free(v->t);
  free(v);
}
bool vt_resize(Vt *v, uint16_t x, uint16_t y, uint16_t w, uint16_t h) {
  if (ghostty_terminal_resize(v->t, x, y, w, h))
    return false;
  v->size = (GhosttySizeReportSize){y, x, w, h};
  return true;
}
#define SET(name, arg)                                                         \
  ghostty_terminal_set(v->t, GHOSTTY_TERMINAL_OPT_##name, arg)
#define GET(name, arg)                                                         \
  ghostty_terminal_get(v->t, GHOSTTY_TERMINAL_DATA_##name, arg)
Vt *vt_new(uint16_t x, uint16_t y, uint16_t w, uint16_t h) {
  Vt *v = calloc(1, sizeof(Vt));
  const bool track = true;
  // Ghostty prunes whole pages. Keep slack behind the 5000-line viewport cap.
  const size_t lines = 8192, bytes = 64u << 20, apc = 8192;
  const uint64_t limit = 16u << 20;

  if (!v || ghostty_terminal_new(NULL, &v->t, x, y) ||
      GET(COLOR_PALETTE_DEFAULT, &v->defaults) ||
      ghostty_render_state_new(NULL, &v->state) ||
      ghostty_render_state_row_iterator_new(NULL, &v->rows) ||
      ghostty_render_state_row_cells_new(NULL, &v->cells) ||
      ghostty_render_state_image_iterator_new(NULL, &v->images) ||
      ghostty_key_encoder_new(NULL, &v->keys) ||
      ghostty_mouse_encoder_new(NULL, &v->mouse) ||
      ghostty_mouse_encoder_set(
          v->mouse, GHOSTTY_MOUSE_ENCODER_OPT_TRACK_LAST_CELL, &track) ||
      SET(USERDATA, v) || SET(WRITE_PTY, reply) || SET(SIZE, report) ||
      SET(XTVERSION, version) || SET(SCROLLBACK_MAX_BYTES, &bytes) ||
      SET(SCROLLBACK_MAX_LINES, &lines) ||
      SET(KITTY_IMAGE_STORAGE_LIMIT, &limit) ||
      SET(APC_MAX_BYTES_KITTY, &apc) || SET(KITTY_IMAGE_MEDIUM_FILE, NULL) ||
      SET(KITTY_IMAGE_MEDIUM_TEMP_FILE, NULL) ||
      SET(KITTY_IMAGE_MEDIUM_SHARED_MEM, NULL) || !vt_resize(v, x, y, w, h)) {
    vt_free(v);
    return NULL;
  }
  return v;
}
static GhosttyColorRgb unpack(uint32_t rgb) {
  return (GhosttyColorRgb){(uint8_t)(rgb >> 16), (uint8_t)(rgb >> 8),
                           (uint8_t)rgb};
}
void vt_theme(Vt *v, uint32_t foreground, uint32_t background, uint32_t cursor,
              const uint32_t *overrides) {
  GhosttyColorRgb fg = unpack(foreground), bg = unpack(background);
  GhosttyColorRgb caret = unpack(cursor), palette[256];
  // Always start from the SDK palette, even when removing an old override.
  for (size_t i = 0; i < 256; ++i)
    palette[i] = overrides[i] == UINT32_MAX ? v->defaults[i] : unpack(overrides[i]);
  SET(COLOR_FOREGROUND, &fg);
  SET(COLOR_BACKGROUND, &bg);
  SET(COLOR_CURSOR, cursor == UINT32_MAX ? NULL : &caret);
  SET(COLOR_PALETTE, &palette);
}
static bool mode(Vt *v, uint16_t n) {
  GhosttyTerminalModeConfig m = {.mode = ghostty_mode_new(n, false)};
  return !GET(MODE, &m) && m.value;
}
void vt_end_sync(Vt *v) {
  GhosttyTerminalModeConfig m = {.mode = ghostty_mode_new(2026, false),
                                 .value = false};
  SET(MODE, &m);
}
static unsigned paste_mode(Vt *v) {
  GhosttyTerminalScreen screen = 0;
  GET(ACTIVE_SCREEN, &screen);
  return mode(v, 2004) | ((screen != 0) << 1);
}
uint32_t vt_modes(Vt *v) {
  uint8_t kitty = 0;
  GET(KITTY_KEYBOARD_FLAGS, &kitty);
  return paste_mode(v) | (mode(v, 1) << 2) | (mode(v, 1000) << 3) |
         (mode(v, 1002) << 4) | (mode(v, 1003) << 5) | (mode(v, 1004) << 6) |
         (mode(v, 2026) << 7) | ((uint32_t)kitty << 8);
}
size_t vt_write(Vt *v, const uint8_t *p, size_t len) {
  // Don't miss a disable + re-enable in one PTY read during staged paste.
  unsigned prev = paste_mode(v);
  size_t changes = 0, start = 0;
  if (v->discard_partial && len) {
    GhosttyTerminalWriteStop stop =
        GHOSTTY_INIT_SIZED(GhosttyTerminalWriteStop);
    GhosttyResult result = ghostty_terminal_vt_write_until(
        v->t, p, len, GHOSTTY_TERMINAL_BOUNDARY_GROUND, &stop);
    if (result == GHOSTTY_SUCCESS || result == GHOSTTY_NO_VALUE) {
      start = stop.consumed;
      v->written = 0;
      unsigned next = paste_mode(v);
      changes += next != prev;
      prev = next;
      v->discard_partial = !(stop.reached & GHOSTTY_TERMINAL_BOUNDARY_GROUND);
    }
  }
  for (size_t i = start; i < len; i++) {
    if (p[i] != 'h' && p[i] != 'l' && p[i] != 'c' && i + 1 < len)
      continue;
    ghostty_terminal_vt_write(v->t, p + start, i + 1 - start);
    start = i + 1;
    unsigned next = paste_mode(v);
    changes += next != prev;
    prev = next;
  }
  return changes;
}
// A query split at the replay watermark still belongs to the lost history.
void vt_mute_partial(Vt *v) {
  bool ground = false;
  v->discard_partial = !GET(VT_GROUND, &ground) && !ground;
}
size_t vt_replies(Vt *v, const uint8_t **p) {
  *p = v->replies;
  size_t n = v->written;
  v->written = 0;
  return n;
}
size_t vt_title(Vt *v, const uint8_t **p) {
  GhosttyString s = {0};
  GET(TITLE, &s);
  *p = s.ptr;
  return s.len;
}
void vt_scrollbar(Vt *v, uint64_t *total, uint64_t *offset) {
  GhosttyTerminalScrollbar s = {0};
  GET(SCROLLBAR, &s);
  *total = s.total - s.len;
  *offset = s.offset;
}
void vt_scroll(Vt *v, size_t row) {
  // ROW pins a page even when it happens to be the bottom row. Only
  // BOTTOM resumes following new output.
  uint64_t total, offset;
  vt_scrollbar(v, &total, &offset);
  GhosttyTerminalScrollViewport scroll = {
      .tag = row >= total ? GHOSTTY_TERMINAL_SCROLL_VIEWPORT_BOTTOM
                          : GHOSTTY_TERMINAL_SCROLL_VIEWPORT_ROW,
      .value.row = row};
  ghostty_terminal_scroll_viewport(v->t, scroll);
}

typedef struct {
  uint32_t fg, bg;
  uint16_t flags;
  uint8_t wide, selected, len;
  uint8_t text[64];
  uint8_t default_ansi_fg;
} Cell;
_Static_assert(sizeof(Cell) == 80, "RawCell layout");
static uint32_t pack(GhosttyColorRgb c) {
  return ((uint32_t)c.r << 16) | (c.g << 8) | c.b;
}
static uint32_t color(GhosttyRenderStateRowCells cells,
                      GhosttyRenderStateRowCellsData key) {
  GhosttyColorRgb c;
  return ghostty_render_state_row_cells_get(cells, key, &c) ? UINT32_MAX : pack(c);
}
#define STATE(key, arg)                                                        \
  ghostty_render_state_get(v->state, GHOSTTY_RENDER_STATE_DATA_##key, arg)
#define CELL(key, arg)                                                         \
  ghostty_render_state_row_cells_get(                                          \
      v->cells, GHOSTTY_RENDER_STATE_ROW_CELLS_DATA_##key, arg)
bool vt_snapshot(Vt *v, Cell *out, size_t cap, uint16_t *cursor,
                 uint8_t *dirty, size_t rows, bool full) {
  const size_t cols = v->size.columns;
  if (rows != v->size.rows || !cols || cap != rows * cols)
    return false;
  memset(dirty, 0, rows);
  if (ghostty_render_state_update(v->state, v->t) ||
      STATE(ROW_ITERATOR, &v->rows))
    return false;
  bool visible = false, has = false;
  GhosttyCursorStyle style = 0;
  STATE(CURSOR_VISIBLE, &visible);
  STATE(CURSOR_VIEWPORT_HAS_VALUE, &has);
  STATE(CURSOR_VISUAL_STYLE, &style);
  if (has) {
    STATE(CURSOR_VIEWPORT_X, cursor);
    STATE(CURSOR_VIEWPORT_Y, cursor + 1);
  }
  cursor[2] = visible && has ? (uint16_t)style : UINT16_MAX;
  // A detached viewport may have discarded its scratch grid after clean().
  uint16_t y = 0;
  size_t count = 0;
  while (full ? ghostty_render_state_row_iterator_next(v->rows)
              : ghostty_render_state_row_iterator_next_dirty(v->rows, &y)) {
    if (full)
      y = (uint16_t)count;
    if (y >= rows || dirty[y])
      return false;
    size_t n = (size_t)y * cols;
    const size_t end = n + cols;
    if (ghostty_render_state_row_get(
            v->rows, GHOSTTY_RENDER_STATE_ROW_DATA_CELLS, &v->cells))
      return false;
    while (ghostty_render_state_row_cells_next(v->cells)) {
      if (n >= end)
        return false;
      Cell *c = &out[n++];
      GhosttyCell raw = 0;
      GhosttyStyle s;
      ghostty_style_default(&s);
      bool selected = false;
      GhosttyCellWide wide = 0;
      CELL(RAW, &raw);
      CELL(STYLE, &s);
      CELL(SELECTED, &selected);
      ghostty_cell_get(raw, GHOSTTY_CELL_DATA_WIDE, &wide);
      c->flags = s.flags;
      c->wide = (uint8_t)wide;
      c->selected = selected;
      c->fg = color(v->cells, GHOSTTY_RENDER_STATE_ROW_CELLS_DATA_FG_COLOR);
      c->bg = color(v->cells, GHOSTTY_RENDER_STATE_ROW_CELLS_DATA_BG_COLOR);
      // Keep the source index only for stock ANSI colors. RGB and OSC 4
      // overrides must survive even when they resemble a different ANSI slot.
      c->default_ansi_fg = UINT8_MAX;
      if (s.fg_color.tag == GHOSTTY_STYLE_COLOR_PALETTE) {
        uint8_t i = s.fg_color.value.palette;
        if (i < 16 && c->fg == pack(v->defaults[i]))
          c->default_ansi_fg = i;
      }
      GhosttyBuffer buf = {.ptr = c->text, .cap = sizeof(c->text)};
      if (!CELL(GRAPHEMES_UTF8, &buf))
        c->len = (uint8_t)buf.len;
      else {
        c->text[0] = '?';
        c->len = 1;
      }
    }
    if (n != end)
      return false;
    dirty[y] = 1;
    count++;
  }
  return (!full || count == rows) && !ghostty_render_state_clean(v->state);
}
typedef struct {
  uint64_t generation;
  uint32_t id;
  int32_t layer, z, col, row;
  uint32_t dx, dy, width, height, sx, sy, sw, sh;
} Placement;
_Static_assert(sizeof(Placement) == 64, "Placement layout");
bool vt_images(Vt *v) { return !STATE(IMAGE_ITERATOR, &v->images); }
#define IMAGE(key, field)                                                      \
  ghostty_render_state_image_get(                                              \
      v->images, GHOSTTY_RENDER_STATE_IMAGE_DATA_##key, &p->field)
bool vt_next_image(Vt *v, Placement *p) {
  if (!ghostty_render_state_image_iterator_next(v->images))
    return false;
  return !(IMAGE(IMAGE_ID, id) || IMAGE(IMAGE_GENERATION, generation) ||
           IMAGE(LAYER, layer) || IMAGE(Z, z) || IMAGE(VIEWPORT_COL, col) ||
           IMAGE(VIEWPORT_ROW, row) || IMAGE(CELL_OFFSET_X, dx) ||
           IMAGE(CELL_OFFSET_Y, dy) || IMAGE(PIXEL_WIDTH, width) ||
           IMAGE(PIXEL_HEIGHT, height) || IMAGE(SOURCE_X, sx) ||
           IMAGE(SOURCE_Y, sy) || IMAGE(SOURCE_WIDTH, sw) ||
           IMAGE(SOURCE_HEIGHT, sh));
}
size_t vt_pixels(Vt *v, uint32_t id, uint32_t *w, uint32_t *h,
                 const uint8_t **data) {
  GhosttyKittyGraphics g;
  if (GET(KITTY_GRAPHICS, &g))
    return 0;
  GhosttyKittyGraphicsImage im = ghostty_kitty_graphics_image(g, id);
  GhosttyString s;
  if (!im ||
      ghostty_kitty_graphics_image_get(
          im, GHOSTTY_KITTY_GRAPHICS_IMAGE_DATA_WIDTH, w) ||
      ghostty_kitty_graphics_image_get(
          im, GHOSTTY_KITTY_GRAPHICS_IMAGE_DATA_HEIGHT, h) ||
      ghostty_kitty_graphics_image_get(
          im, GHOSTTY_KITTY_GRAPHICS_IMAGE_DATA_PIXELS, &s))
    return 0;
  *data = s.ptr;
  return s.len;
}
bool vt_has_selection(Vt *v) {
  GhosttySelection sel;
  return !GET(SELECTION, &sel);
}
bool vt_select(Vt *v, int kind, uint16_t x, uint32_t y, uint16_t end_x,
               uint32_t end_y) {
  GhosttySelection sel = {0};
  if (kind == 0)
    return !SET(SELECTION, NULL);
  if (kind == 4) {
    if (ghostty_terminal_select_all(v->t, &sel))
      return false;
  } else {
    GhosttyPoint p = {.tag = GHOSTTY_POINT_TAG_SCREEN,
                      .value.coordinate = {x, y}};
    GhosttyPoint end = {.tag = GHOSTTY_POINT_TAG_SCREEN,
                        .value.coordinate = {end_x, end_y}};
    if (ghostty_terminal_grid_ref(v->t, p, &sel.start) ||
        ghostty_terminal_grid_ref(v->t, end, &sel.end))
      return false;
    if (kind == 2) {
      GhosttyTerminalSelectWordOptions opts =
          GHOSTTY_INIT_SIZED(GhosttyTerminalSelectWordOptions);
      opts.ref = sel.start;
      if (ghostty_terminal_select_word(v->t, &opts, &sel))
        return false;
    } else if (kind == 3) {
      GhosttyTerminalSelectLineOptions opts =
          GHOSTTY_INIT_SIZED(GhosttyTerminalSelectLineOptions);
      opts.ref = sel.start;
      if (ghostty_terminal_select_line(v->t, &opts, &sel))
        return false;
    }
  }
  return !SET(SELECTION, &sel);
}
size_t vt_selection(Vt *v, uint8_t **out) {
  GhosttySelection sel;
  GhosttyFormatter f;
  size_t n = 0;
  const bool unwrap = true;
  if (GET(SELECTION, &sel) || ghostty_formatter_terminal_new(NULL, &f, v->t))
    return 0;
  if (!ghostty_formatter_set(f, GHOSTTY_FORMATTER_OPT_SELECTION, &sel) &&
      !ghostty_formatter_set(f, GHOSTTY_FORMATTER_OPT_UNWRAP, &unwrap))
    ghostty_formatter_format_alloc(f, NULL, out, &n);
  ghostty_formatter_free(f);
  return n;
}

uint32_t vt_first_char(Vt *v, uint32_t row) {
  GhosttyPoint point = {.tag = GHOSTTY_POINT_TAG_SCREEN,
                        .value.coordinate = {0, row}};
  GhosttyGridRef ref;
  GhosttyCell cell;
  uint32_t cp = 0;
  if (!ghostty_terminal_grid_ref(v->t, point, &ref) &&
      !ghostty_grid_ref_cell(&ref, &cell))
    ghostty_cell_get(cell, GHOSTTY_CELL_DATA_CODEPOINT, &cp);
  return cp;
}
static GhosttyKey keycode(const char *key) {
  if (key[0] && !key[1]) {
    if (key[0] >= 'a' && key[0] <= 'z')
      return GHOSTTY_KEY_A + key[0] - 'a';
    if (key[0] >= '0' && key[0] <= '9')
      return GHOSTTY_KEY_DIGIT_0 + key[0] - '0';
  }
  if (key[0] == 'f') {
    int n = atoi(key + 1);
    if (n >= 1 && n <= 24)
      return GHOSTTY_KEY_F1 + n - 1;
  }
#define KEY(name, code)                                                        \
  if (!strcmp(key, name))                                                      \
  return GHOSTTY_KEY_##code
  KEY("enter", ENTER);
  KEY("return", ENTER);
  KEY("escape", ESCAPE);
  KEY("backspace", BACKSPACE);
  KEY("space", SPACE);
  KEY(" ", SPACE);
  KEY("tab", TAB);
  KEY("left", ARROW_LEFT);
  KEY("right", ARROW_RIGHT);
  KEY("up", ARROW_UP);
  KEY("down", ARROW_DOWN);
  KEY("home", HOME);
  KEY("end", END);
  KEY("delete", DELETE);
  KEY("insert", INSERT);
  KEY("pageup", PAGE_UP);
  KEY("pagedown", PAGE_DOWN);
  KEY("[", BRACKET_LEFT);
  KEY("]", BRACKET_RIGHT);
  KEY("/", SLASH);
  KEY("\\", BACKSLASH);
  KEY(";", SEMICOLON);
  KEY(",", COMMA);
  KEY(".", PERIOD);
  KEY("'", QUOTE);
  KEY("-", MINUS);
  KEY("=", EQUAL);
  KEY("`", BACKQUOTE);
  return 0;
}
size_t vt_key(Vt *v, const char *key, uint16_t mods, int action, uint8_t *dst,
              size_t cap) {
  GhosttyKey code = keycode(key);
  GhosttyKeyEvent event;
  if (!code || ghostty_key_event_new(NULL, &event))
    return 0;
  ghostty_key_encoder_set_from_terminal(v->keys, v->t);
  ghostty_key_event_set_action(event, action);
  ghostty_key_event_set_key(event, code);
  ghostty_key_event_set_mods(event, mods);
  uint8_t ch;
  if (!key[1] || code == GHOSTTY_KEY_SPACE) {
    ch = code == GHOSTTY_KEY_SPACE ? ' ' : (uint8_t)key[0];
    ghostty_key_event_set_unshifted_codepoint(event, ch);
    if ((mods & 1) && ch >= 'a' && ch <= 'z')
      ch -= 'a' - 'A';
    ghostty_key_event_set_utf8(event, (GhosttyString){&ch, 1});
  }
  size_t n = 0;
  if (ghostty_key_encoder_encode(v->keys, event, dst, cap, &n))
    n = 0;
  ghostty_key_event_free(event);
  return n;
}
size_t vt_mouse(Vt *v, float col, float row, int code, uint8_t *dst,
                size_t cap) {
  GhosttyMouseEvent event;
  if (ghostty_mouse_event_new(NULL, &event))
    return 0;
  GhosttyMouseEncoderSize size = GHOSTTY_INIT_SIZED(GhosttyMouseEncoderSize);
  size.cell_width = v->size.cell_width;
  size.cell_height = v->size.cell_height;
  size.screen_width = size.cell_width * v->size.columns;
  size.screen_height = size.cell_height * v->size.rows;
  bool drag = code == 32;
  ghostty_mouse_encoder_set_from_terminal(v->mouse, v->t);
  ghostty_mouse_encoder_set(v->mouse, GHOSTTY_MOUSE_ENCODER_OPT_SIZE, &size);
  ghostty_mouse_encoder_set(
      v->mouse, GHOSTTY_MOUSE_ENCODER_OPT_ANY_BUTTON_PRESSED, &drag);
  ghostty_mouse_event_set_position(
      event,
      (GhosttyMousePosition){col * size.cell_width, row * size.cell_height});
  ghostty_mouse_event_set_action(event, code == 3 ? GHOSTTY_MOUSE_ACTION_RELEASE
                                        : drag || code == 35
                                            ? GHOSTTY_MOUSE_ACTION_MOTION
                                            : GHOSTTY_MOUSE_ACTION_PRESS);
  if (code != 35)
    ghostty_mouse_event_set_button(event, code == 64 ? GHOSTTY_MOUSE_BUTTON_FOUR
                                          : code == 65
                                              ? GHOSTTY_MOUSE_BUTTON_FIVE
                                              : GHOSTTY_MOUSE_BUTTON_LEFT);
  size_t n = 0;
  if (ghostty_mouse_encoder_encode(v->mouse, event, dst, cap, &n))
    n = 0;
  ghostty_mouse_event_free(event);
  return n;
}
