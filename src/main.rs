#![no_std]
#![no_main]
#![deny(
    clippy::mem_forget,
    reason = "mem::forget is generally not safe to do with esp_hal types, especially those \
    holding buffers for the duration of a data transfer."
)]




extern crate alloc;
mod cst816s;

mod display_line_buffer_providers;

use alloc::{boxed::Box, rc::Rc};
use core::default::Default;
use cst816s::CST816S;
use esp_backtrace as _; // this enables panic + backtrace via defmt
use defmt_rtt as _;     // global defmt logger
use defmt::info;
use defmt;
use display_line_buffer_providers::DrawBuffer;

use embassy_executor::Spawner;
use embassy_time::{Duration, Instant, Timer};
use embedded_hal_bus::spi::ExclusiveDevice;

use esp_hal::{
    clock::CpuClock,
    delay::Delay,
    gpio::{self, Input, Output, Pull},
    i2c::master::I2c,
    spi::master::Spi,
    time::Rate,
    timer::systimer::SystemTimer,
    Blocking,
};

use gc9a01::{prelude::*, Gc9a01, SPIDisplayInterface};
use slint::platform::{software_renderer::MinimalSoftwareWindow, PointerEventButton, WindowEvent};


#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    defmt::panic!("Panic: {:?}", info);
}


slint::include_modules!();

const WINDOW_WIDTH: i32 = 240;
const WINDOW_HEIGHT: i32 = 240;

esp_bootloader_esp_idf::esp_app_desc!();

#[esp_hal_embassy::main]
async fn main(spawner: Spawner) {
    let config = esp_hal::Config::default().with_cpu_clock(CpuClock::max());
    let peripherals = esp_hal::init(config);

    esp_alloc::heap_allocator!(size: 64 * 1024);

    let timer0 = SystemTimer::new(peripherals.SYSTIMER);
    esp_hal_embassy::init(timer0.alarm0);

    let mut delay = Delay::new();
    info!("✓ MCU");

    // ------------------------ DISPLAY SET UP ------------------------

    Output::new(
        peripherals.GPIO2,
        gpio::Level::High,
        esp_hal::gpio::OutputConfig::default(),
    );

    let sck = peripherals.GPIO10;
    let mosi = peripherals.GPIO11;
    let miso = peripherals.GPIO47;

    let cs_output = Output::new(
        peripherals.GPIO9,
        gpio::Level::Low,
        esp_hal::gpio::OutputConfig::default(),
    );

    let dc_output = Output::new(
        peripherals.GPIO8,
        gpio::Level::Low,
        esp_hal::gpio::OutputConfig::default(),
    );

    let mut led_reset = Output::new(
        peripherals.GPIO14,
        gpio::Level::Low,
        esp_hal::gpio::OutputConfig::default(),
    );

    let spi = Spi::new(
        peripherals.SPI2,
        esp_hal::spi::master::Config::default()
            .with_mode(esp_hal::spi::Mode::_0)
            .with_frequency(Rate::from_mhz(20)),
    )
    .unwrap()
    .with_miso(miso)
    .with_mosi(mosi)
    .with_sck(sck);

    info!("✓ SPI");
    let spi_dev = ExclusiveDevice::new_no_delay(spi, cs_output).unwrap();
    let interface = SPIDisplayInterface::new(spi_dev, dc_output);

    let mut display = Gc9a01::new(
        interface,
        DisplayResolution240x240,
        DisplayRotation::Rotate0,
    );

    display.clear_fit().unwrap();
    display.reset(&mut led_reset, &mut delay).unwrap();
    display.init(&mut delay).unwrap();
    info!("✓ Display");

    // ------------------------ TOUCH PAD SET UP ------------------------
    // Create a new peripheral object with the described wiring and standard
    // I2C clock speed:
    let i2c = I2c::new(peripherals.I2C0, {
        esp_hal::i2c::master::Config::default().with_frequency(Rate::from_khz(100))
    })
    .unwrap()
    .with_sda(peripherals.GPIO6)
    .with_scl(peripherals.GPIO7);

    info!("✓ I2C");

    let touch_int = Input::new(
        peripherals.GPIO5,
        esp_hal::gpio::InputConfig::default().with_pull(Pull::Up),
    );
    let touch_rst = Output::new(
        peripherals.GPIO13,
        gpio::Level::Low,
        esp_hal::gpio::OutputConfig::default(),
    );
    let mut touchpad = CST816S::new(i2c, touch_int, touch_rst);
    touchpad.setup(&mut delay).unwrap();
    info!("✓ Touchpad");
    // ------------------------ SLINT SET UP ------------------------
    let window = MinimalSoftwareWindow::new(
        slint::platform::software_renderer::RepaintBufferType::ReusedBuffer,
    );

    window.set_size(slint::PhysicalSize::new(
        WINDOW_WIDTH as u32,
        WINDOW_WIDTH as u32,
    ));

    slint::platform::set_platform(Box::new(EspBackend {
        window: window.clone(),
    }))
    .unwrap();

    let mut line_buffer =[slint::platform::software_renderer::Rgb565Pixel(0); WINDOW_WIDTH as usize];

    let app_window = AppWindow::new().unwrap();
    info!("✓ Slint");
    spawner.spawn(touch(touchpad, window.clone())).ok();

    loop {
        slint::platform::update_timers_and_animations();
        window.draw_if_needed(|renderer| {
            renderer.render_by_line(DrawBuffer {
                display: &mut display,
                line_buffer: &mut line_buffer,
            });

        });

        if window.has_active_animations() {
            continue;
        }
        Timer::after(Duration::from_millis(100)).await;
    }

}

#[embassy_executor::task]
async fn touch(
    mut touchpad: CST816S<I2c<'static, Blocking>, Input<'static>, Output<'static>>,
    window: Rc<MinimalSoftwareWindow>,
) -> ! {
    info!("✓ Touch task");
    loop {
        if let Some(evt) = touchpad.read_one_touch_event(true).await {
            info!("Touched {:?}", evt);
            let position = slint::LogicalPosition::new(
                (WINDOW_WIDTH - evt.x) as _,
                (WINDOW_HEIGHT - evt.y) as _,
            );
            if evt.action == 0 {
                window.dispatch_event(WindowEvent::PointerPressed {
                    position,
                    button: PointerEventButton::Left,
                });
            } else if evt.action == 2 {
                window.dispatch_event(WindowEvent::PointerMoved { position });
            } else if evt.action == 1 {
                window.dispatch_event(WindowEvent::PointerReleased {
                    position,
                    button: PointerEventButton::Left,
                })
            }
        }
    }
}

struct EspBackend {
    window: Rc<MinimalSoftwareWindow>,
}

impl slint::platform::Platform for EspBackend {
    fn create_window_adapter(
        &self,
    ) -> Result<Rc<dyn slint::platform::WindowAdapter>, slint::PlatformError> {
        Ok(self.window.clone())
    }

    fn duration_since_start(&self) -> core::time::Duration {
        Instant::now()
            .duration_since(Instant::from_micros(0))
            .into()
    }
}
