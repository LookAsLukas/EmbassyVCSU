#![no_std]
#![no_main]

use core::net::Ipv4Addr;
use core::str::FromStr;

use embassy_executor::Spawner;
use embassy_net::{
    IpListenEndpoint,
    Ipv4Cidr,
    Runner,
    Stack,
    StackResources,
    StaticConfigV4,
    tcp::TcpSocket,
};
use embassy_sync::blocking_mutex::raw::NoopRawMutex;
use embassy_sync::mutex::Mutex;
use embassy_time::{Duration, Timer};
use embedded_io_async::{Read, Write};
use serde::{Deserialize, Serialize};
use esp_alloc as _;
use esp_backtrace as _;
use esp_hal::{
    clock::CpuClock,
    interrupt::software::SoftwareInterruptControl,
    ram,
    rng::Rng,
    timer::timg::TimerGroup,
};
use esp_println::{print, println};
use esp_radio::wifi::{Config, ControllerConfig, Interface, WifiController, ap::AccessPointConfig};

esp_bootloader_esp_idf::esp_app_desc!();

#[derive(Serialize, Deserialize, Clone, Copy, Debug)]
struct Rgb { r: u8, g: u8, b: u8 }

#[derive(Serialize, Deserialize, Clone, Copy, Debug)]
struct AppState {
    switch1: bool,
    switch2: bool,
    rgb: Rgb,
    light_sensor: u32,
}

static STATE: Mutex<NoopRawMutex, AppState> = Mutex::new(AppState {
    switch1: false,
    switch2: false,
    rgb: Rgb { r: 0, g: 0, b: 0 },
    light_sensor: 0,
});

fn show_leds(color: Rgb) {
    // Add your FastLED logic here
    for _ in 0..3 {
        // FastLED.show(); 
    }
}

macro_rules! mk_static {
    ($t:ty,$val:expr) => {{
        static STATIC_CELL: static_cell::StaticCell<$t> = static_cell::StaticCell::new();
        #[deny(unused_attributes)]
        let x = STATIC_CELL.uninit().write(($val));
        x
    }};
}

#[esp_hal::main]
async fn main(spawner: Spawner) -> ! {
    esp_println::logger::init_logger_from_env();
    let config = esp_hal::Config::default().with_cpu_clock(CpuClock::max());
    let peripherals = esp_hal::init(config);

    esp_alloc::heap_allocator!(#[ram(reclaimed)] size: 64 * 1024);
    esp_alloc::heap_allocator!(size: 36 * 1024);

    let timg0 = TimerGroup::new(peripherals.TIMG0);
    let sw_int = SoftwareInterruptControl::new(peripherals.SW_INTERRUPT);
    esp_rtos::start(timg0.timer0, sw_int.software_interrupt0);

    let access_point_config = Config::AccessPoint(AccessPointConfig::default().with_ssid("esp-radio"));
    let device = Interface::access_point();
    let controller = WifiController::new(
        peripherals.WIFI,
        ControllerConfig::default().with_initial_config(access_point_config),
    ).unwrap();

    let gw_ip_addr = Ipv4Addr::new(192, 168, 2, 1);
    let config = embassy_net::Config::ipv4_static(StaticConfigV4 {
        address: Ipv4Cidr::new(gw_ip_addr, 24),
        gateway: Some(gw_ip_addr),
        dns_servers: Default::default(),
    });

    let rng = Rng::new();
    let seed = (rng.random() as u64) << 32 | rng.random() as u64;

    let (stack, runner) = embassy_net::new(
        device,
        config,
        mk_static!(StackResources<3>, StackResources::<3>::new()),
        seed,
    );

    spawner.spawn(connection(controller).unwrap()).unwrap();
    spawner.spawn(net_task(runner).unwrap()).unwrap();
    spawner.spawn(run_dhcp(stack, "192.168.2.1").unwrap()).unwrap();

    let mut rx_buffer = [0; 1536];
    let mut tx_buffer = [0; 1536];
    let mut socket = TcpSocket::new(stack, &mut rx_buffer, &mut tx_buffer);

    loop {
        socket.accept(IpListenEndpoint { addr: None, port: 8080 }).await.ok();
        
        let mut buffer = [0u8; 1024];
        let len = socket.read(&mut buffer).await.unwrap_or(0);
        let request = core::str::from_utf8(&buffer[..len]).unwrap_or("");

        let mut response_body = [0u8; 128];
        let mut response_len = 0;

        if request.starts_with("GET /switch1") {
            let mut state = STATE.lock().await;
            state.switch1 = !state.switch1;
            response_len = serde_json_core::to_slice(&state.switch1, &mut response_body).unwrap();
        } else if request.starts_with("GET /switch2") {
            let mut state = STATE.lock().await;
            state.switch2 = !state.switch2;
            response_len = serde_json_core::to_slice(&state.switch2, &mut response_body).unwrap();
        } else if request.starts_with("GET /state") {
            let state = STATE.lock().await;
            response_len = serde_json_core::to_slice(&*state, &mut response_body).unwrap();
        } else if request.starts_with("POST /rgb") {
            if let Some(body_start) = request.find("\r\n\r\n") {
                let json_part = &request[body_start + 4..];
                if let Ok((new_rgb, _)) = serde_json_core::from_str::<Rgb>(json_part) {
                    let mut state = STATE.lock().await;
                    state.rgb = new_rgb;
                    show_leds(new_rgb);
                    response_len = serde_json_core::to_slice(&state.rgb, &mut response_body).unwrap();
                }
            }
        }

        if response_len > 0 {
            let header = "HTTP/1.0 200 OK\r\nContent-Type: application/json\r\n\r\n";
            let _ = socket.write_all(header.as_bytes()).await;
            let _ = socket.write_all(&response_body[..response_len]).await;
        }

        socket.flush().await.ok();
        socket.close().await;
    }
}

#[embassy_executor::task]
async fn run_dhcp(stack: Stack<'static>, gw_ip_addr: &'static str) {
    use core::net::{Ipv4Addr, SocketAddrV4};
    use edge_dhcp::io::{self, DEFAULT_SERVER_PORT};
    use edge_dhcp::server::{Server, ServerOptions};
    use edge_nal::UdpBind;
    use edge_nal_embassy::{Udp, UdpBuffers};

    let ip = Ipv4Addr::from_str(gw_ip_addr).unwrap();
    let mut buf = [0u8; 1500];
    let mut gw_buf = [Ipv4Addr::UNSPECIFIED];

    let buffers = UdpBuffers::<3, 1024, 1024, 10>::new();
    let unbound_socket = Udp::new(stack, &buffers);
    let mut bound_socket = unbound_socket.bind(core::net::SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, DEFAULT_SERVER_PORT))).await.unwrap();

    loop {
        _ = io::server::run(&mut Server::<_, 64>::new_with_et(ip), &ServerOptions::new(ip, Some(&mut gw_buf)), &mut bound_socket, &mut buf).await;
        Timer::after(Duration::from_millis(500)).await;
    }
}

#[embassy_executor::task]
async fn connection(controller: WifiController<'static>) {
    loop {
        let ev = controller.wait_for_access_point_connected_event_async().await;
        match ev {
            Ok(esp_radio::wifi::ap::EventInfo::Connected(info)) => println!("Station connected: {:?}", info),
            Ok(esp_radio::wifi::ap::EventInfo::Disconnected(info)) => println!("Station disconnected: {:?}", info),
            _ => (),
        }
        Timer::after(Duration::from_millis(5000)).await
    }
}

#[embassy_executor::task]
async fn net_task(mut runner: Runner<'static, Interface>) {
    runner.run().await
}
