#![no_std]

#![no_main]



use defmt_rtt as _;

use panic_probe as _;



use embassy_executor::Spawner;

use embassy_rp::bind_interrupts;

use embassy_rp::gpio::{Input, Level, Pull, Output};

use embassy_rp::i2c::{self, I2c, Blocking};

use embassy_rp::peripherals::PIO0;

use embassy_rp::pio::{InterruptHandler, Pio};

use embassy_rp::pio_programs::ws2812::{PioWs2812, PioWs2812Program};

use embassy_time::{Duration, Ticker, Timer};

use smart_leds::RGB8;

use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;

use embassy_sync::signal::Signal;

use embassy_sync::mutex::Mutex; // Added for safe cross-task sharing



use display_interface_i2c::I2CInterface;

use embedded_graphics::{

    mono_font::{ascii::FONT_6X10, MonoTextStyle},

    pixelcolor::BinaryColor,

    prelude::*,

    text::{Baseline, Text},

};

use ssd1306::{prelude::*, Ssd1306, mode::BufferedGraphicsMode};



use embassy_rp::pio_programs::rotary_encoder::{PioEncoder, Direction, PioEncoderProgram};



type MyDisplay = Ssd1306<

    I2CInterface<I2c<'static, embassy_rp::peripherals::I2C0, Blocking>>, 

    DisplaySize128x64, 

    BufferedGraphicsMode<DisplaySize128x64>

>;



bind_interrupts!(struct Irqs {

    PIO0_IRQ_0 => InterruptHandler<PIO0>;

    I2C0_IRQ => i2c::InterruptHandler<embassy_rp::peripherals::I2C0>;

});



const NUM_LEDS: usize = 64;

const MODE_COUNT: usize = 3;



const MODE_NAMES: [&str; MODE_COUNT] = ["RGB", "Custom", "Circles"];

const OPTION_NAMES: [&[&str]; MODE_COUNT] = [

    &["Speed"],

    &["Hue", "Sat", "Val"],

    &["x", "y"]

];



static ENCODER_SIGNAL: Signal<CriticalSectionRawMutex, i8> = Signal::new();

static BUTTON_SIGNAL: Signal<CriticalSectionRawMutex, bool> = Signal::new();



static STATE: Mutex<CriticalSectionRawMutex, AppState> = Mutex::new(AppState {

    current_mode: 0,

    selected_idx: 0,

    is_editing: false,

    rgb_speed: 10,

    custom_h: 0,

    custom_s: 255,

    custom_v: 128,

    circle_x: 4,

    circle_y: 4,

});



fn get_option_count(mode: usize) -> usize {

    OPTION_NAMES[mode].len()

}



fn get_item_name(mode: usize, idx: usize) -> &'static str {

    if idx == 0 { "Mode" } else { OPTION_NAMES[mode][idx - 1] }

}



#[derive(Copy, Clone)]

struct AppState {

    current_mode: usize,

    selected_idx: usize,

    is_editing: bool,

    rgb_speed: u8,

    custom_h: u16,

    custom_s: u8,

    custom_v: u8,

    circle_x: u8,

    circle_y: u8,

}



fn uint_to_str(val: u32, buf: &mut [u8; 16]) -> &str {

    let mut temp = val;

    let mut len = 0;

    if temp == 0 {

        buf[0] = b'0';

        len = 1;

    } else {

        while temp > 0 {

            buf[len] = (temp % 10) as u8 + b'0';

            temp /= 10;

            len += 1;

        }

        buf[..len].reverse();

    }

    core::str::from_utf8(&buf[..len]).unwrap()

}



fn get_item_value<'a>(mode: usize, idx: usize, state: &AppState, buf: &'a mut [u8; 16]) -> &'a str {

    if idx == 0 {

        return MODE_NAMES[mode];

    }

    let val = match mode {

        0 => { if idx == 1 { state.rgb_speed as u32 } else { 0 } }

        1 => {

            match idx {

                1 => state.custom_h as u32,

                2 => state.custom_s as u32,

                3 => state.custom_v as u32,

                _ => 0,

            }

        }

        2 => {

            match idx {

                1 => state.circle_x as u32,

                2 => state.circle_y as u32,

                _ => 0,

            }

        }

        _ => 0,

    };

    uint_to_str(val, buf)

}



fn adjust_value(mode: usize, idx: usize, state: &mut AppState, delta: i32) {

    if idx == 0 {

        if delta > 0 {

            state.current_mode = (state.current_mode + 1) % MODE_COUNT;

        } else {

            state.current_mode = (state.current_mode + MODE_COUNT - 1) % MODE_COUNT;

        }

        state.is_editing = false;

        return;

    }



    let step = if delta > 0 { 1 } else { -1 };

    match mode {

        0 => {

            if idx == 1 {

                if step > 0 { state.rgb_speed = state.rgb_speed.saturating_add(1); }

                else { state.rgb_speed = state.rgb_speed.saturating_sub(1); }

            }

        }

        1 => {

            match idx {

                1 => {

                    if step > 0 { state.custom_h = state.custom_h.wrapping_add(200); }

                    else { state.custom_h = state.custom_h.wrapping_sub(200); }

                }

                2 => {

                    if step > 0 { state.custom_s = state.custom_s.saturating_add(1); }

                    else { state.custom_s = state.custom_s.saturating_sub(1); }

                }

                3 => {

                    if step > 0 { state.custom_v = state.custom_v.saturating_add(1); }

                    else { state.custom_v = state.custom_v.saturating_sub(1); }

                }

                _ => {}

            }

        }

        2 => {

            match idx {

                1 => {

                    if step > 0 { state.circle_x = (state.circle_x + 1) % 8; }

                    else { state.circle_x = (state.circle_x + 7) % 8; }

                }

                2 => {

                    if step > 0 { state.circle_y = (state.circle_y + 1) % 8; }

                    else { state.circle_y = (state.circle_y + 7) % 8; }

                }

                _ => {}

            }

        }

        _ => {}

    }

}



fn navigate_next(state: &mut AppState) {

    if state.is_editing { return; }

    let max = get_option_count(state.current_mode) + 1;

    state.selected_idx = (state.selected_idx + 1) % max;

}



fn navigate_prev(state: &mut AppState) {

    if state.is_editing { return; }

    let max = get_option_count(state.current_mode) + 1;

    if state.selected_idx == 0 {

        state.selected_idx = max - 1;

    } else {

        state.selected_idx -= 1;

    }

}



fn render_menu(state: &AppState, display: &mut MyDisplay) {

    display.clear(BinaryColor::Off).unwrap();

    

    let style = MonoTextStyle::new(&FONT_6X10, BinaryColor::On);

    let y_start = 10;

    let line_height = 12;

    let count = get_option_count(state.current_mode) + 1;

    

    for i in 0..count.min(4) {

        let y = y_start + (i * line_height) as i32;

        let name = get_item_name(state.current_mode, i);

        

        let mut val_buf = [0u8; 16];

        let val = get_item_value(state.current_mode, i, state, &mut val_buf);

        

        let prefix = if i == state.selected_idx {

            if state.is_editing { "> " } else { "- " }

        } else {

            "  "

        };

        

        let mut line_buf = [0u8; 32];

        let mut pos = 0;

        

        for b in prefix.as_bytes() { line_buf[pos] = *b; pos += 1; }

        for b in name.as_bytes() { line_buf[pos] = *b; pos += 1; }

        line_buf[pos] = b':'; pos += 1;

        line_buf[pos] = b' '; pos += 1;

        for b in val.as_bytes() { line_buf[pos] = *b; pos += 1; }

        

        let line_str = core::str::from_utf8(&line_buf[..pos]).unwrap();

        

        Text::with_baseline(line_str, Point::new(0, y), style, Baseline::Top)

            .draw(display)

            .unwrap();

    }

    display.flush().unwrap(); 

}



fn hsv_to_rgb_gamma(h: u16, s: u8, v: u8) -> RGB8 {

    let region = h / 10923;

    let remainder: u32 = (h as u32 % 10923) * 6;

    let p = (v as u32 * (255 - s) as u32) >> 8;

    let q = (v as u32 * (255 - ((s as u32 * remainder) >> 16))) >> 8;

    let t = (v as u32 * (255 - ((s as u32 * (65535 - remainder)) >> 16))) >> 8;

    

    let (r_lin, g_lin, b_lin) = match region {

        0 => (v, t as u8, p as u8),

        1 => (q as u8, v, p as u8),

        2 => (p as u8, v, t as u8),

        3 => (p as u8, q as u8, v),

        4 => (t as u8, p as u8, v),

        _ => (v, p as u8, q as u8),

    };

    

    RGB8 {

        r: gamma_table(r_lin as usize),

        g: gamma_table(g_lin as usize),

        b: gamma_table(b_lin as usize),

    }

}



fn gamma_table(val: usize) -> u8 {

    const GAMMA: [u8; 256] = {

        let mut table = [0u8; 256];

        let mut i = 0;

        while i < 256 {

            table[i] = ((i as f32 / 255.0) * (i as f32 / 255.0) * 255.0) as u8;

            i += 1;

        }

        table

    };

    GAMMA[val.min(255)]

}



#[embassy_executor::task]

async fn encoder_task(mut encoder: PioEncoder<'static, PIO0, 1>) {

    loop {

        match encoder.read().await {

            Direction::Clockwise => ENCODER_SIGNAL.signal(1),

            Direction::CounterClockwise => ENCODER_SIGNAL.signal(-1),

        }

        Timer::after_millis(20).await;

    }

}



#[embassy_executor::task]

async fn btn_task(mut btn: Input<'static>) {

    loop {

        btn.wait_for_low().await;

        BUTTON_SIGNAL.signal(true);

        btn.wait_for_high().await;

        Timer::after_millis(20).await;

    }

}



#[embassy_executor::task]

async fn menu_task(mut display: MyDisplay) {

    // Initial display draw

    {

        let s = STATE.lock().await;

        render_menu(&s, &mut display);

    }



    loop {

        Timer::after_millis(25).await;



        let rot_delta = ENCODER_SIGNAL.try_take().unwrap_or(0);

        let btn_pressed = BUTTON_SIGNAL.try_take().unwrap_or(false);



        if btn_pressed || rot_delta != 0 {

            let mut local_state = {

                let s = STATE.lock().await;

                *s

            };



            if btn_pressed {

                local_state.is_editing = !local_state.is_editing;

            }

            

            if rot_delta != 0 {

                if local_state.is_editing {

                    adjust_value(local_state.current_mode, local_state.selected_idx, &mut local_state, rot_delta as i32);

                } else {

                    if rot_delta > 0 { navigate_next(&mut local_state); }

                    else { navigate_prev(&mut local_state); }

                }

            }



            {

                let mut s = STATE.lock().await;

                *s = local_state;

            }



            render_menu(&local_state, &mut display);

        }

    }

}



#[embassy_executor::main]

async fn main(_spawner: Spawner) {

    let p = embassy_rp::init(Default::default());



    let mut led = Output::new(p.PIN_25, Level::Low);

    led.set_high();

    

    let Pio { mut common, sm0, sm1, .. } = Pio::new(p.PIO0, Irqs);

    let program = PioWs2812Program::new(&mut common);

    let mut ws2812 = PioWs2812::new(&mut common, sm0, p.DMA_CH0, p.PIN_10, &program);

    let mut leds = [RGB8::default(); NUM_LEDS];

    

    let mut i2c_config = i2c::Config::default();

    i2c_config.frequency = 400_000; 

    let i2c = I2c::new_blocking(p.I2C0, p.PIN_13, p.PIN_12, i2c_config);



    let interface = I2CInterface::new(i2c, 0x3C, 0x40);

    let mut display = Ssd1306::new(interface, DisplaySize128x64, DisplayRotation::Rotate0)

        .into_buffered_graphics_mode();

    display.init().unwrap();



    let pin_btn = Input::new(p.PIN_6, Pull::Up);

    let prg = PioEncoderProgram::new(&mut common);

    let encoder = PioEncoder::new(&mut common, sm1, p.PIN_7, p.PIN_8, &prg);

    

    let mut hue_offset: u16 = 0;

    let mut radius: u16 = 0;

    

    _spawner.spawn(encoder_task(encoder)).unwrap();

    _spawner.spawn(btn_task(pin_btn)).unwrap();

    _spawner.spawn(menu_task(display)).unwrap();



    loop {

        Timer::after_millis(10).await;

        led.toggle();



        let (mode, speed, c_h, c_s, c_v, c_x, c_y) = {

            let s = STATE.lock().await;

            (s.current_mode, s.rgb_speed, s.custom_h, s.custom_s, s.custom_v, s.circle_x, s.circle_y)

        };



        match mode {

            0 => { // RGB

                for (i, pixel) in leds.iter_mut().enumerate() {

                    let hue = (hue_offset + (i as u16 * 1024)) & 0xFFFF;

                    *pixel = hsv_to_rgb_gamma(hue, 255, 128);

                }

                hue_offset = hue_offset.wrapping_add((speed as u16) * 5);

            },

            1 => { // Custom

                let color = hsv_to_rgb_gamma(c_h, c_s, c_v);

                for pixel in leds.iter_mut() {

                    *pixel = color;

                }

            },

            2 => { // Circles

                for (i, pixel) in leds.iter_mut().enumerate() {

                    let x = (i % 8) as i32;

                    let y = (i / 8) as i32;

                    let cx = c_x as i32;

                    let cy = c_y as i32;

                    let r = radius as i32;

                    

                    if (x - cx) * (x - cx) + (y - cy) * (y - cy) <= r * r {

                        *pixel = hsv_to_rgb_gamma(1000, 255, 128);

                    } else {

                        *pixel = hsv_to_rgb_gamma(0, 0, 0);

                    }

                }

                radius = (radius + 1) % 5;

            },

            _ => {}

        }

        let _ = ws2812.write(&leds).await;

    }

} 

