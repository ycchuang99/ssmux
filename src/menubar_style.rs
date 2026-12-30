use objc2::{define_class, msg_send, rc::Retained, DefinedClass, MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{
    NSBezierPath, NSBox, NSBoxType, NSColor, NSImage, NSImageView, NSTitlePosition, NSView,
};
use objc2_foundation::{NSObjectProtocol, NSPoint, NSRect, NSString};
use std::cell::Cell;

pub fn rgb(hex: u32) -> Retained<NSColor> {
    let component = |shift: u32| f64::from((hex >> shift) & 255) / 255.;
    NSColor::colorWithSRGBRed_green_blue_alpha(component(16), component(8), component(0), 1.)
}

pub const MINT: u32 = 0x64e6bf;
pub const AMBER: u32 = 0xffb177;
pub const MUTED: u32 = 0xb0c0d6;

pub fn surface(parent: &NSView, fill: u32, radius: f64) -> Retained<NSBox> {
    let bg = NSBox::new(parent.mtm());
    bg.setBoxType(NSBoxType::Custom);
    bg.setTitlePosition(NSTitlePosition::NoTitle);
    bg.setBorderWidth(0.);
    bg.setFillColor(&rgb(fill));
    bg.setCornerRadius(radius);
    parent.addSubview(&bg);
    bg
}

pub fn symbol(parent: &NSView, name: &str, frame: NSRect) -> Retained<NSImageView> {
    let image = NSImageView::new(parent.mtm());
    image.setFrame(frame);
    image.setImage(
        NSImage::imageWithSystemSymbolName_accessibilityDescription(
            &NSString::from_str(name),
            None,
        )
        .as_deref(),
    );
    image.setContentTintColor(Some(&rgb(MINT)));
    parent.addSubview(&image);
    image
}

define_class!(
    #[unsafe(super = NSView)]
    #[thread_kind = MainThreadOnly]
    #[ivars = Cell<[usize;4]>]
    pub struct TunnelChart;
    unsafe impl NSObjectProtocol for TunnelChart {}
    impl TunnelChart {
        #[unsafe(method(drawRect:))]
        fn draw_chart(&self, _:NSRect){
            self.draw_lines();

        }
    }
);
impl TunnelChart {
    fn draw_lines(&self) {
        let counts = self.ivars().get();
        let total = counts.iter().sum::<usize>();
        if total == 0 {
            return;
        }
        let width = self.bounds().size.width;
        let mut index = 0;
        // Keep the summary legible even with hundreds of configured sessions.
        let lines = counts.map(|n| n.min(4));
        let step = 58. / lines.iter().sum::<usize>() as f64;
        for (count, color) in lines.into_iter().zip([MINT, 0x9bb9ff, MUTED, AMBER]) {
            rgb(color).setStroke();
            for _ in 0..count {
                let y = 62. - (index as f64 + 0.5) * step;
                let mid = 33. + (y - 33.) * 0.18;
                let path = NSBezierPath::bezierPath();
                path.setLineWidth(1.6);
                path.moveToPoint(NSPoint::new(4., y));
                path.lineToPoint(NSPoint::new(width * 0.16, y));
                path.curveToPoint_controlPoint1_controlPoint2(
                    NSPoint::new(width * 0.5, mid),
                    NSPoint::new(width * 0.34, y),
                    NSPoint::new(width * 0.32, mid),
                );
                path.curveToPoint_controlPoint1_controlPoint2(
                    NSPoint::new(width * 0.84, y),
                    NSPoint::new(width * 0.68, mid),
                    NSPoint::new(width * 0.66, y),
                );
                path.lineToPoint(NSPoint::new(width, y));
                path.stroke();
                index += 1;
            }
        }
    }
    pub fn new(mtm: MainThreadMarker) -> Retained<Self> {
        let view = Self::alloc(mtm).set_ivars(Cell::default());
        unsafe { msg_send![super(view), init] }
    }
    pub fn update(&self, counts: [usize; 4]) {
        self.ivars().set(counts);
        self.setNeedsDisplay(true);
    }
}
