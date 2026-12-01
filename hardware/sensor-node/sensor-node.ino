// OneAuto sensor-bus node: reference firmware for an ESP32 with an SN65HVD230 CAN transceiver (docs/design/sensor-bus.md).
// UNTESTED: written without the hardware. Arduino-ESP32 core 2.x or 3.x; libraries OneWire and DallasTemperature.
//
// It reads one DS18B20 and one analogue input, announces itself, beats once a second and publishes each value at its
// period on OneAuto's sensor bus (11-bit identifiers, 500 kbit/s). Its node identifier (1 to 62) is kept in flash:
// type "id 21" and Enter on the USB serial console (115200 baud) to change it; out of the box it comes from the chip.
//
// To make another sensor: edit VALUES and read() below. Nothing changes on OneAuto's side.

#include <Arduino.h>
#include <Preferences.h>
#include <OneWire.h>
#include <DallasTemperature.h>
#include "driver/twai.h"

// --- Pins (any free GPIOs) ---
const int CAN_TX = 5;      // to the SN65HVD230's D (TXD)
const int CAN_RX = 4;      // from its R (RXD)
const int ONE_WIRE = 15;   // the DS18B20's data, with 4.7 kΩ to 3.3 V
const int ANALOG = 34;     // an ADC1 input, 0 to 3.1 V (a divider for anything higher)

// --- What this node is ---
const char *NAME = "Bay sensor";   // up to 21 characters
const uint8_t FW_MAJOR = 1, FW_MINOR = 0;

// Units: 0 none, 1 °C, 2 bar, 3 kPa, 4 V, 5 A, 6 %, 7 rpm, 8 km/h, 9 L, 10 L/h, 11 degrees, 12 g, 13 lux, 14 ppm, 15 Pa.
// A value is raw × 10^exp; the suggested channel is one of OneAuto's names, or "" for none.
struct Val {
  const char *name;   // up to 14 characters
  uint8_t unit;
  int8_t exp;
  uint16_t period_ms;
  const char *chan;   // up to 28 characters
};
const Val VALUES[] = {
  {"Temperature", 1, -2, 1000, "ambient.temp_c"},
  {"Analogue A0", 4, -3, 200, ""},
};
const uint8_t NVALUES = sizeof(VALUES) / sizeof(VALUES[0]);

// --- The protocol ---
const uint8_t HOST = 1, VALUE = 2, HEARTBEAT = 4, ANNOUNCE = 6, ANNOUNCE_REQ = 0x01, ALL = 63;

Preferences prefs;
OneWire oneWire(ONE_WIRE);
DallasTemperature ds(&oneWire);
uint8_t node = 1;
uint32_t uid = 0;
uint32_t nextBeat = 0, announceAt = 1;  // announce at start
uint32_t nextValue[8];
int32_t lastRaw[8];
bool fault[8];
uint32_t dsAsked = 0;
String line;

uint16_t canId(uint8_t kind, uint8_t n) { return (uint16_t)((kind << 6) | (n & 63)); }

bool send(uint16_t id, const uint8_t *d, uint8_t len) {
  twai_message_t m = {};
  m.identifier = id;
  m.data_length_code = len;
  memcpy(m.data, d, len);
  return twai_transmit(&m, pdMS_TO_TICKS(20)) == ESP_OK;
}

// The announce, part by part, with the end frame's count and byte sum (as crates/oneauto-can/src/bus.rs).
uint8_t parts = 0, sum = 0;
void part(const uint8_t *d, uint8_t len) {
  if (send(canId(ANNOUNCE, node), d, len)) {
    parts++;
    for (uint8_t i = 0; i < len; i++) sum += d[i];
  }
  delay(2);
}
void chunks(uint8_t p0, uint8_t n, const char *s) {
  size_t len = strlen(s);
  for (uint8_t k = 0; k < n && 7 * k < len; k++) {
    uint8_t d[8] = {(uint8_t)(p0 + k)};
    uint8_t c = 0;
    while (c < 7 && 7 * k + c < len) { d[1 + c] = s[7 * k + c]; c++; }
    part(d, 1 + c);
  }
}
void announce() {
  parts = 0; sum = 0;
  uint8_t head[8] = {0x00, NVALUES, FW_MAJOR, FW_MINOR, (uint8_t)uid, (uint8_t)(uid >> 8), (uint8_t)(uid >> 16), (uint8_t)(uid >> 24)};
  part(head, 8);
  chunks(0x01, 3, NAME);
  for (uint8_t i = 0; i < NVALUES; i++) {
    const Val &v = VALUES[i];
    uint8_t info[6] = {(uint8_t)(0x10 + i), v.unit, (uint8_t)v.exp, (uint8_t)v.period_ms, (uint8_t)(v.period_ms >> 8), 0};
    part(info, 6);
    chunks(0x20 + 2 * i, 2, v.name);
    chunks(0x30 + 4 * i, 4, v.chan);
  }
  // The end frame is not counted in itself.
  uint8_t end[3] = {0x7F, parts, sum};
  send(canId(ANNOUNCE, node), end, 3);
}

// A value's raw reading (raw × 10^exp is the value); false: the sensor has none now (sent with the fault flag).
bool read(uint8_t i, int32_t &raw) {
  if (i == 0) {
    float c = ds.getTempCByIndex(0);
    if (c == DEVICE_DISCONNECTED_C || c < -55 || c > 125) return false;
    raw = lroundf(c * 100.0f);
    return true;
  }
  raw = analogReadMilliVolts(ANALOG);
  return true;
}

void setup() {
  Serial.begin(115200);
  uint64_t mac = ESP.getEfuseMac();
  uid = (uint32_t)mac ^ (uint32_t)(mac >> 32);
  prefs.begin("sensorbus", false);
  node = prefs.getUChar("id", 1 + uid % 62);
  if (node < 1 || node > 62) node = 1 + uid % 62;
  ds.begin();
  ds.setWaitForConversion(false);
  ds.requestTemperatures();
  dsAsked = millis();
  twai_general_config_t g = TWAI_GENERAL_CONFIG_DEFAULT((gpio_num_t)CAN_TX, (gpio_num_t)CAN_RX, TWAI_MODE_NORMAL);
  twai_timing_config_t t = TWAI_TIMING_CONFIG_500KBITS();
  twai_filter_config_t f = TWAI_FILTER_CONFIG_ACCEPT_ALL();
  if (twai_driver_install(&g, &t, &f) != ESP_OK || twai_start() != ESP_OK) Serial.println("CAN: no driver");
  randomSeed(uid);
  for (uint8_t i = 0; i < 8; i++) { nextValue[i] = 0; fault[i] = true; lastRaw[i] = 0; }
  Serial.printf("OneAuto sensor node %u (uid %08lx): %s\n", node, (unsigned long)uid, NAME);
}

void loop() {
  uint32_t now = millis();
  // OneAuto's requests: announce again, after a short random wait so several nodes don't all answer at once.
  twai_message_t m;
  while (twai_receive(&m, 0) == ESP_OK) {
    if (!m.extd && !m.rtr && m.data_length_code >= 1 && m.data[0] == ANNOUNCE_REQ &&
        (m.identifier == canId(HOST, node) || m.identifier == canId(HOST, ALL)))
      announceAt = now + 1 + random(200);
  }
  // A bus-off (a wiring fault, or two nodes on one identifier): recover.
  twai_status_info_t st;
  if (twai_get_status_info(&st) == ESP_OK && st.state == TWAI_STATE_BUS_OFF) twai_initiate_recovery();
  if (st.state == TWAI_STATE_STOPPED) twai_start();
  if (announceAt && (int32_t)(now - announceAt) >= 0) { announceAt = 0; announce(); }
  // The DS18B20: a conversion every second, read when done.
  if (now - dsAsked >= 1000) { ds.requestTemperatures(); dsAsked = now; }
  if ((int32_t)(now - nextBeat) >= 0) {
    nextBeat = now + 1000;
    uint16_t up = (uint16_t)min<uint32_t>(now / 1000, 65535);
    uint8_t d[8] = {0, (uint8_t)up, (uint8_t)(up >> 8), NVALUES, (uint8_t)uid, (uint8_t)(uid >> 8), (uint8_t)(uid >> 16), (uint8_t)(uid >> 24)};
    send(canId(HEARTBEAT, node), d, 8);
  }
  for (uint8_t i = 0; i < NVALUES; i++) {
    if ((int32_t)(now - nextValue[i]) < 0) continue;
    nextValue[i] = now + VALUES[i].period_ms;
    int32_t raw = 0;
    bool ok = read(i, raw);
    uint8_t d[6] = {i, (uint8_t)raw, (uint8_t)(raw >> 8), (uint8_t)(raw >> 16), (uint8_t)(raw >> 24), (uint8_t)(ok ? 0 : 1)};
    send(canId(VALUE, node), d, 6);
  }
  // The console: "id N" sets this node's identifier (1 to 62) and restarts.
  while (Serial.available()) {
    char c = Serial.read();
    if (c == '\n' || c == '\r') {
      if (line.startsWith("id ")) {
        int n = line.substring(3).toInt();
        if (n >= 1 && n <= 62) { prefs.putUChar("id", n); Serial.printf("node id %d: restarting\n", n); delay(100); ESP.restart(); }
        else Serial.println("id: 1 to 62");
      }
      line = "";
    } else if (line.length() < 32) line += c;
  }
}
