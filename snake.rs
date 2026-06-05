#![no_std]
#![no_main]

use embassy_executor::Spawner;
use embassy_rp::spi::{Config, Spi, Blocking};
use embassy_rp::gpio::{Output, Level, Input, Pull};
use embassy_time::{Duration, Timer};
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::signal::Signal;
use cortex_m::asm;

use panic_probe as _;
use defmt_rtt as _;

// ── MAX7219 Registers ──
const REG_DIGIT0: u8 = 0x01;
const REG_SHUTDOWN: u8 = 0x0C;
const REG_INTENSITY: u8 = 0x0A;
const REG_SCANLIMIT: u8 = 0x0B;

// ── Game Constants ──
const DIRECTION_UP: u8 = 1;
const DIRECTION_RIGHT: u8 = 2;
const DIRECTION_DOWN: u8 = 3;
const DIRECTION_LEFT: u8 = 4;
const EMPTY: u8 = 0;
const FILLED: u8 = 1;

// ── Global Signal for Button Input ──
static BUTTON_SIGNAL: Signal<CriticalSectionRawMutex, Option<u8>> = Signal::new();

// ── RNG State ──
static mut RNG_STATE: u32 = 0x12345678;

fn rng_next() -> u32 {
    unsafe {
        RNG_STATE = RNG_STATE.wrapping_mul(1103515245).wrapping_add(12345);
        RNG_STATE
    }
}

fn rng_range(min: u8, max: u8) -> u8 {
    if min >= max { return min; }
    let range = (max - min + 1) as u32;
    ((rng_next() % range) as u8) + min
}

// ── Buzzer Helpers ──
// Busy-wait microsecond delay (~30 nops ≈ 1µs at 125MHz)
fn delay_us(us: u32) {
    for _ in 0..(us * 30) {
        asm::nop();
    }
}

// Generate square wave tone: frequency in Hz, duration in ms
fn buzz(buzzer: &mut Output<'_>, frequency_hz: u32, duration_ms: u32) {
    if frequency_hz == 0 || duration_ms == 0 {
        buzzer.set_low();
        return;
    }
    let period_us = 1_000_000 / frequency_hz;
    let half_period_us = period_us / 2;
    let total_cycles = (duration_ms * 1000) / period_us;
    
    for _ in 0..total_cycles {
        buzzer.toggle();
        delay_us(half_period_us);
    }
    buzzer.set_low();
}

// Sound effects (async for patterns)
async fn tick(buzzer: &mut Output<'_>) {
    buzz(buzzer, 2000, 30);  // 2kHz, 30ms - movement tick
}

async fn eat(buzzer: &mut Output<'_>) {
    buzz(buzzer, 3000, 80);  // 3kHz, 80ms - eat reward
}

async fn win_sound(buzzer: &mut Output<'_>) {
    // Happy ascending arpeggio
    buzz(buzzer, 1000, 100);
    Timer::after(Duration::from_millis(50)).await;
    buzz(buzzer, 1500, 100);
    Timer::after(Duration::from_millis(50)).await;
    buzz(buzzer, 2000, 150);
}

async fn lose_sound(buzzer: &mut Output<'_>) {
    // Sad descending tone
    buzz(buzzer, 2000, 150);
    Timer::after(Duration::from_millis(50)).await;
    buzz(buzzer, 1500, 150);
    Timer::after(Duration::from_millis(50)).await;
    buzz(buzzer, 800, 200);
}

// ── Button Task (runs concurrently) ──
#[embassy_executor::task]
async fn button_task(
    mut btn_up: Input<'static>,
    mut btn_down: Input<'static>,
    mut btn_left: Input<'static>,
    mut btn_right: Input<'static>,
) {
    loop {
        Timer::after(Duration::from_millis(10)).await;  // Poll every 10ms
        
        let pressed = if btn_up.is_low() {
            Some(DIRECTION_UP)
        } else if btn_down.is_low() {
            Some(DIRECTION_DOWN)
        } else if btn_left.is_low() {
            Some(DIRECTION_LEFT)
        } else if btn_right.is_low() {
            Some(DIRECTION_RIGHT)
        } else {
            None
        };
        
        BUTTON_SIGNAL.signal(pressed);
    }
}

// ── Main Entry Point ──
#[embassy_executor::main]
async fn main(spawner: Spawner) {
    defmt::info!("Snake starting...");

    let p = embassy_rp::init(Default::default());

    // Initialize buttons (pull-up: LOW = pressed)
    let btn_up = Input::new(p.PIN_26, Pull::Up);
    let btn_down = Input::new(p.PIN_15, Pull::Up);
    let btn_left = Input::new(p.PIN_14, Pull::Up);
    let btn_right = Input::new(p.PIN_27, Pull::Up);

    // Spawn button task
    spawner.spawn(button_task(btn_up, btn_down, btn_left, btn_right)).unwrap();

    // Initialize MAX7219 (SPI0: CLK=18, DIN=19, CS=20)
    let mut cs = Output::new(p.PIN_20, Level::High);
    let spi_config = Config::default();
    let mut spi = Spi::new_blocking(p.SPI0, p.PIN_18, p.PIN_19, p.PIN_16, spi_config);

    init_max7219(&mut spi, &mut cs);
    defmt::info!("Display ready!");

    // Initialize buzzer on GPIO 22
    let mut buzzer = Output::new(p.PIN_22, Level::Low);

    // Win/Lose patterns (8x8 grid, row-major)
    let win: [u8; 64] = [
        0, 0, 0, 0, 0, 0, 0, 0,
        0, 0, 0, 0, 0, 0, 1, 0,
        0, 1, 0, 0, 0, 1, 0, 0,
        0, 0, 1, 0, 1, 0, 0, 0,
        0, 0, 0, 1, 0, 0, 0, 0,
        0, 0, 0, 0, 0, 0, 0, 0,
        0, 0, 0, 0, 0, 0, 0, 0,
        0, 0, 0, 0, 0, 0, 0, 0,
    ];
    let lose: [u8; 64] = [
        0, 0, 0, 0, 0, 0, 0, 0,
        0, 1, 0, 0, 0, 0, 1, 0,
        0, 0, 1, 0, 0, 1, 0, 0,
        0, 0, 0, 1, 1, 0, 0, 0,
        0, 0, 0, 1, 1, 0, 0, 0,
        0, 0, 1, 0, 0, 1, 0, 0,
        0, 1, 0, 0, 0, 0, 1, 0,
        0, 0, 0, 0, 0, 0, 0, 0,
    ];

    // Game state
    let mut game: [u8; 64] = [EMPTY; 64];
    let mut body: [u8; 64] = [0; 64];
    let mut body_len: usize = 3;
    let mut direction: u8 = DIRECTION_RIGHT;
    let mut food: u8 = 10;
    let mut game_result: u8 = 0;  // 0=playing, 1=win, 2=lose
    let mut speed: u8 = 150;

    // Initialize snake in middle
    body[0] = 32; body[1] = 31; body[2] = 30;
    for i in 0..body_len {
        game[body[i] as usize] = FILLED;
    }
    game[food as usize] = FILLED;
    render(&mut spi, &mut cs, &game);

    // ── Main Game Loop ──
    loop {
        // 1. Read button input (non-blocking poll)
        if let Some(inp) = BUTTON_SIGNAL.try_take() {
            if let Some(dir) = inp {
                // Prevent 180° turns
                match (direction, dir) {
                    (DIRECTION_UP, DIRECTION_DOWN) => {}
                    (DIRECTION_DOWN, DIRECTION_UP) => {}
                    (DIRECTION_LEFT, DIRECTION_RIGHT) => {}
                    (DIRECTION_RIGHT, DIRECTION_LEFT) => {}
                    _ => direction = dir,
                }
            }
        }

        // 2. Game logic (only if playing)
        if game_result == 0 {
            let head_x = body[0] % 8;
            let head_y = body[0] / 8;
            
            // Calculate new head position (wrap around edges)
            let (new_x, new_y) = match direction {
                DIRECTION_UP => (head_x, (head_y + 7) % 8),
                DIRECTION_DOWN => (head_x, (head_y + 1) % 8),
                DIRECTION_LEFT => ((head_x + 7) % 8, head_y),
                DIRECTION_RIGHT => ((head_x + 1) % 8, head_y),
                _ => (head_x, head_y),
            };
            let new_head = new_y * 8 + new_x;

            // Check if ate food
            if new_head == food {
                body_len += 1;
                
                // Spawn new food (with safety limit to avoid infinite loop)
                let mut attempts = 0;
                loop {
                    food = rng_range(0, 63);
                    let mut on_snake = false;
                    for i in 0..body_len {
                        if food == body[i] {
                            on_snake = true;
                            break;
                        }
                    }
                    if !on_snake || attempts > 100 {
                        break;
                    }
                    attempts += 1;
                }
                
                // Speed up slightly (cap minimum)
                if speed > 50 {
                    speed -= 5;
                }
                
                // Win condition
                if body_len >= 10 {
                    game_result = 1;
                }
                
                // Play eat sound
                eat(&mut buzzer).await;
            }

            // Move body (shift positions)
            for i in (1..body_len).rev() {
                body[i] = body[i - 1];
            }
            
            // Check self-collision
            for i in 0..body_len {
                if new_head == body[i] {
                    game_result = 2;
                    break;
                }
            }
            
            // Update head
            body[0] = new_head;
            
            // Play movement tick
            tick(&mut buzzer).await;
        }

        // 3. Update display grid
        for i in 0..64 {
            game[i] = EMPTY;
        }
        for i in 0..body_len {
            game[body[i] as usize] = FILLED;
        }
        game[food as usize] = FILLED;

        // 4. Render
        render(&mut spi, &mut cs, &game);

        // 5. Game over handling
        if game_result != 0 {
            // Show win/lose pattern
            if game_result == 1 {
                render(&mut spi, &mut cs, &win);
                win_sound(&mut buzzer).await;
            } else {
                render(&mut spi, &mut cs, &lose);
                lose_sound(&mut buzzer).await;
            }
            
            Timer::after(Duration::from_millis(1000)).await;
            
            // Clear display
            for i in 0..8 {
                write_register(&mut spi, &mut cs, REG_DIGIT0 + i, 0x00);
            }
            
            // Wait for restart (flash + poll for button)
            loop {
                // Flash animation
                for i in 0..8 {
                    write_register(&mut spi, &mut cs, REG_DIGIT0 + i, 0xFF);
                }
                Timer::after(Duration::from_millis(300)).await;
                for i in 0..8 {
                    write_register(&mut spi, &mut cs, REG_DIGIT0 + i, 0x00);
                }
                Timer::after(Duration::from_millis(300)).await;
                
                // Check for restart button
                if let Some(inp) = BUTTON_SIGNAL.try_take() {
                    if inp.is_some() {
                        // Debounce
                        Timer::after(Duration::from_millis(100)).await;
                        while BUTTON_SIGNAL.try_take().is_some() {
                            Timer::after(Duration::from_millis(50)).await;
                        }
                        
                        // Reset game
                        body[0] = 32; body[1] = 31; body[2] = 30;
                        body_len = 3;
                        direction = DIRECTION_RIGHT;
                        food = 10;
                        game_result = 0;
                        speed = 150;
                        
                        // Clear signal
                        let _ = BUTTON_SIGNAL.take();
                        break;
                    }
                }
            }
        }

        // 6. Frame timing
        Timer::after(Duration::from_millis(speed as u64)).await;
    }
}

// ── MAX7219 Functions ──
fn init_max7219(spi: &mut Spi<'_, embassy_rp::peripherals::SPI0, Blocking>, cs: &mut Output<'_>) {
    write_register(spi, cs, REG_SHUTDOWN, 0x01);      // Normal operation
    write_register(spi, cs, REG_SCANLIMIT, 0x07);      // All 8 rows
    write_register(spi, cs, REG_INTENSITY, 0x08);      // Medium brightness
    for row in 0..8 {
        write_register(spi, cs, REG_DIGIT0 + row, 0x00);
    }
}

fn write_register(spi: &mut Spi<'_, embassy_rp::peripherals::SPI0, Blocking>, cs: &mut Output<'_>, reg: u8,  u8) {
    cs.set_low();
    let _ = spi.blocking_write(&[reg, data]);
    cs.set_high();
}

fn render(spi: &mut Spi<'_, embassy_rp::peripherals::SPI0, Blocking>, cs: &mut Output<'_>, game: &[u8; 64]) {
    for row in 0..8 {
        let mut  u8 = 0;
        for col in 0..8 {
            if game[row * 8 + col] != EMPTY {
                data |= 1 << (7 - col);
            }
        }
        write_register(spi, cs, REG_DIGIT0 + row as u8, data);
    }
}
