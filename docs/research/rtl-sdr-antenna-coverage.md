# Automotive Antenna Integration & RF Use-Case Coverage Specification
**Target Vehicle:** a 2016 compact diesel sedan (the reference car)  
**Target Receiver:** RTL-SDR Blog V4L (Lite) — R828S Tuner (500 kHz – 1.766 GHz, 2-Path Diplexer Front-End)  
**Document Purpose:** Hardware integration blueprint, coaxial routing topology, RF gain/overload mitigation rules, and band-by-band coverage matrix for an embedded Linux car headunit.

---

## 1. System Overview & Architectural Constraints

The **RTL-SDR Blog V4L** utilizes the Rafael Micro **R828S** tuner chip with a **two-path diplexer** front-end:
* **Path 1 (HF):** 500 kHz – 28.8 MHz via an integrated 28.8 MHz upconverter.
* **Path 2 (VHF/UHF/L-Band):** 28.8 MHz – 1.766 GHz on a single shared RF input (lacking the triplexed VHF/UHF isolation present on the discontinued V4).

Because a single dongle is shared across **AM/FM broadcast radio**, **433.92 MHz TPMS**, **162 MHz marine AIS**, and **1090 MHz aircraft ADS-B**, the antenna subsystem must:
1. Capture both low-band broadcast wavelengths (meters) and high-band UHF/L-band wavelengths (centimeters).
2. Combine two physically separate antennas onto a single 50Ω SMA port without injecting DC voltage or triggering tuner saturation from local FM broadcast towers.
3. Survive automotive thermal cycles, dashboard vibration, and switching power supply EMI.

---

## 2. Dual-Antenna Coaxial Topology (reference car)

### 2.1 Physical Signal Flow

```text
[Antenna A: Stock Ford Front-Roof Mast Whip] (Part: AV1T18A886AA, Passive, No Phantom Power)
       │
       ▼  (Factory Coax behind Dash: Fakra Z Female OR Motorola DIN Male)
[Adapter 1: Fakra Z Male / DIN Female ──► SMA Male]
       │
       ├──────────────────────────────────────────────────────┐
       │                                                      ▼
       │                                    [50Ω 2-to-1 RF Combiner / Diplexer]
       │                                    • Budget: Passive 50Ω SMA Y-Combiner (~3.5 dB loss)
       │                                    • Pro: VHF/UHF Duplexer (<170 MHz / >350 MHz, ~0.2 dB loss)
       │                                                      ▲
       ├──────────────────────────────────────────────────────┘
       │
[Adapter 2: 3m RG174 Coax (SMA Male)]
       │
[Antenna B: 433 MHz Magnetic Quarter-Wave Whip] (3 dBi, ~14.3 cm radiator, Rear Parcel Shelf)
       │
       ▼  (Common Output Port)
[Strain-Relief Pigtail: 15–20 cm Flexible RG316 (SMA Male ──► SMA Female)]
       │
       ▼
[RTL-SDR Blog V4L (Lite)] ──► (Shielded USB 2.0 + Ferrite Choke) ──► [Linux Headunit SBC]
```

### 2.2 Vehicle-Specific Hardware Notes (reference car)

* **Stock Antenna Characteristics:** The reference car uses a passive front-roof mast antenna (`AV1T18A886AA`) optimized for **530 kHz – 108 MHz** (AM/FM). It does **not** use an inline 12V phantom-powered mast amplifier, so **no inline DC block** is required between the stock cable and the combiner.
* **Dashboard Connector Variants:**
  * *2015–2018 Pre-Facelift (MyFord Dock / 4.2" display):* Typically terminates in a standard round **Motorola DIN Male** plug (or single Fakra Z).
  * *2018+ Facelift (SYNC 3 / 6.5" touchscreen):* Terminates in a single **Fakra Z (Water Blue / Universal)** connector.
* **Secondary Antenna Placement (Sedan Cabin):** Mount the 433 MHz magnetic whip on the **rear parcel shelf** beneath the rear windshield glass (grounded against the metal rear decklid frame). This position provides:
  * Clear sky view through non-metallic glass for **1090 MHz ADS-B** and **137 MHz weather satellites**.
  * Proximity to rear wheel wells and unobstructed cabin path to front wheel wells for **433.92 MHz TPMS**.
  * Complete weather, theft, and parking-garage clearance protection.
* **Engine & Electrical EMI Profile:** The 1.5L TDCi diesel engine lacks high-voltage spark ignition coils, keeping the AM/HF noise floor low while driving. However, dashboard **12V-to-5V buck converters** switching at 100 kHz – 1.5 MHz can radiate directly into the AM band. Mount the RTL-SDR V4L away from DC-DC converters and clip a **snap-on ferrite bead** onto both ends of the USB cable.

---

## 3. Use-Case Coverage & RF Engineering Matrix

Because a single antenna pair is shared across disparate frequencies, each band relies on specific antenna resonance, harmonic behavior, and receiver gain settings.

| Use Case | Target Frequency | Active Antenna Element | Reception Mechanism & Physics | Expected Range / Performance | V4L Gain & Software Strategy |
| :--- | :--- | :--- | :--- | :--- | :--- |
| **TPMS (Tyre Pressure)** | **433.92 MHz** *(India/EU standard)* | **Antenna B** *(433 MHz Whip)* | Primary quarter-wave resonance (~14.3 cm). Receives ASK/FSK bursts every 30–60s when wheels rotate. | **100% vehicle coverage** (all 4 tyres + spare, plus adjacent cars). | **Manual Gain: `20–28 dB`**, AGC OFF. Default background daemon (`rtl_433`). |
| **Local Weather / ISM Sensors** | **433.92 MHz** | **Antenna B** *(433 MHz Whip)* | Co-channel with TPMS; `rtl_433` decodes ambient temperature/humidity stations simultaneously at zero extra airtime cost. | **50 m – 300 m** line-of-sight while driving past residential/commercial zones. | **Shared with TPMS** (no frequency switch needed). |
| **FM Broadcast Radio** | **87.5 – 108.0 MHz** | **Antenna A** *(Ford Roof Whip)* | Primary OEM resonant design for VHF Band II. Strongest signal source in the vehicle. | **30 km – 80 km** (city & highway broadcast coverage). | **Manual Gain: `10–18 dB`**, AGC OFF. Keep gain low to prevent front-end clipping. |
| **AM Broadcast Radio** | **530 – 1700 kHz** | **Antenna A** *(Ford Roof Whip)* | Capacitive E-field pickup routed into V4L's **28.8 MHz built-in upconverter**. | **50 km – 200+ km** (daytime groundwave; longer at night). | **Manual Gain: `25–35 dB`**, AGC OFF. Tune directly (no offset needed on V4L). |
| **Aircraft Radar (ADS-B)** | **1090.0 MHz** | **Antenna B** *(433 MHz Whip)* | Operates near the **5/8-wave / 3rd-order harmonic** (~1.09 GHz vs. 433 MHz) through the rear glass. | **40 km – 120 km** line-of-sight (tracks cruising jets at 30,000+ ft). | **Manual Gain: `32–40 dB`**, AGC OFF. On-demand or 8s background poll (`readsb`). |
| **Civil Airband Voice** | **118.0 – 137.0 MHz** *(AM)* | **Antenna A + B** *(Combined)* | Both whips act as shortened VHF radiators in the aeronautical band. | **10 km – 40 km** (nearby airports & overhead en-route aircraft). | **Manual Gain: `25–32 dB`**, AM demodulation, squelch enabled. |
| **Marine Vessels (AIS)** | **161.975 & 162.025 MHz** | **Antenna A + B** *(Combined)* | Both channels fit within a single 2.56 MHz capture window (`AIS-catcher`). | **15 km – 45 km** near coastlines, ports, and major shipping lanes. | **Manual Gain: `28–35 dB`**, AGC OFF. On-demand coastal/port mode. |
| **Weather Satellites (NOAA / Meteor)** | **137.1 – 137.9 MHz** | **Antenna B** *(Rear Glass)* | Receive-only APT/LRPT downlink during overhead polar passes (~10–14 min). | **Overhead passes (>30° elevation)** when parked in open sky. | **Manual Gain: `35–42 dB`**, parked vehicle only (`SatDump` CLI). |
| **Wideband Spectrum / Waterfall** | **500 kHz – 1.766 GHz** | **Antenna A + B** | Continuous sweep or 2.56 MHz real-time FFT visualization. | Full band awareness for interference hunting or signal discovery. | **Manual Gain: `15–30 dB`**, user-adjustable slider in UI. |

---

## 4. RF Overload & Coexistence Mitigation (V4L Diplexer Rules)

Because the V4L shares a single tuner input across VHF and UHF—and a budget passive Y-combiner lacks band-pass isolation—strong local FM stations (88–108 MHz) from the Ford roof whip can desensitize weak UHF signals (433 MHz TPMS / 1090 MHz ADS-B) in dense urban areas.

### 4.1 Mandatory Software & Hardware Mitigations

1. **Disable Tuner AGC Globally:** Never run `rtl_433`, `readsb`, or `rtl_fm` with automatic gain control (`-g 0` or auto). High-power FM towers will force the R828S AGC to clamp down, blinding weak TPMS packets. Always pass explicit manual gain values per mode.
2. **Do NOT Install an Inline FM Band-Stop Filter on the Common Line:** While an 88–108 MHz trap protects TPMS/ADS-B, placing it between the combiner and the V4L will block FM radio functionality entirely.
   * *Optional Advanced Upgrade:* If severe urban FM overload occurs on 433 MHz / 1090 MHz, place an inline **88–108 MHz FM Band-Stop Filter** *only* on the **Antenna B** leg, or upgrade the Y-combiner to a true **VHF/UHF Duplexer** (e.g., Diamond MX-72H / Comet CF-416A), which isolates <170 MHz from >350 MHz by >50 dB.
3. **Verify TPMS Sensor Protocol:** Before finalizing frequency presets, confirm whether the vehicle's TPMS sensors use **433.92 MHz RF** (standard for aftermarket/OEM Indian RF TPMS kits) rather than **Bluetooth Low Energy (BLE 2.4 GHz)**, as 2.4 GHz BLE sensors cannot be received by the RTL-SDR V4L.

---

## 5. Installation & Verification Checklist for Integration Agents

1. **Physical Continuity & Isolation Test:**
   * Verify 50Ω continuity from both antenna center pins to the common SMA Male pin, and confirm **no DC voltage** is present on the stock Ford antenna lead with ignition ON.
2. **Baseline Noise Floor Calibration (`rtl_power`):**
   * Run a wideband sweep (`80 MHz – 1100 MHz`) with the engine OFF and engine idling to record baseline noise and identify the strongest local FM carrier frequencies.
3. **Per-Band Gain Tuning:**
   * Tune manual gain (`-g`) in 3 dB increments on **433.92 MHz** and **1090 MHz** until packet decode rate peaks without raising the noise floor.
4. **USB Mechanical Retention:**
   * Secure the RTL-SDR V4L aluminum housing inside the dashboard cavity using high-temperature silicone/Velcro pads and a **20 cm RG316 SMA strain-relief pigtail** so chassis vibrations cannot fatigue the PCB SMA connector.
