//! Direct2D's print control, into our own XPS file or into a Windows print queue.
//!
//! COM calls on objects this thread owns; pointers handed out are live locals.
use crate::device::{Choice, Draw};
use std::ffi::c_void;
use windows::Win32::Foundation::{HMODULE, RPC_E_CHANGED_MODE};
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::Direct3D::*;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::Win32::Graphics::Imaging::*;
use windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_NORMAL;
use windows::Win32::Storage::Packaging::Opc::IOpcPartUri;
use windows::Win32::Storage::Xps::Printing::*;
use windows::Win32::Storage::Xps::*;
use windows::Win32::System::Com::*;
use windows::Win32::System::ProcessStatus::*;
use windows::Win32::System::Threading::GetCurrentProcess;
use windows::Win32::UI::Shell::SHCreateStreamOnFileEx;
use windows::core::{GUID, HSTRING, Interface, Ref, Result, implement};

#[implement(IPrintDocumentPackageTarget)]
struct OwnTarget(IXpsDocumentPackageTarget);
impl IPrintDocumentPackageTarget_Impl for OwnTarget_Impl {
    fn GetPackageTargetTypes(&self, count: *mut u32, types: *mut *mut GUID) -> Result<()> {
        unsafe {
            let memory = CoTaskMemAlloc(size_of::<GUID>()).cast::<GUID>();
            memory.write(ID_DOCUMENTPACKAGETARGET_MSXPS);
            count.write(1);
            types.write(memory);
        }
        Ok(())
    }
    fn GetPackageTarget(
        &self,
        _: *const GUID,
        riid: *const GUID,
        out: *mut *mut c_void,
    ) -> Result<()> {
        unsafe { self.0.query(riid, out).ok() }
    }
    fn Cancel(&self) -> Result<()> {
        Ok(())
    }
}

#[implement(IXpsDocumentPackageTarget)]
struct OwnFile {
    factory: IXpsOMObjectFactory,
    path: HSTRING,
}
impl IXpsDocumentPackageTarget_Impl for OwnFile_Impl {
    fn GetXpsOMPackageWriter(
        &self,
        sequence: Ref<IOpcPartUri>,
        discard: Ref<IOpcPartUri>,
    ) -> Result<IXpsOMPackageWriter> {
        unsafe {
            self.factory.CreatePackageWriterOnFile(
                &self.path,
                std::ptr::null(),
                FILE_ATTRIBUTE_NORMAL.0,
                false,
                XPS_INTERLEAVING_ON,
                sequence.as_ref(),
                None,
                None,
                None,
                discard.as_ref(),
            )
        }
    }
    fn GetXpsOMFactory(&self) -> Result<IXpsOMObjectFactory> {
        Ok(self.factory.clone())
    }
    fn GetXpsType(&self) -> Result<XPS_DOCUMENT_TYPE> {
        Ok(XPS_DOCUMENT_TYPE_XPS)
    }
}

pub struct Print {
    pub draw: Draw,
    pub wic: IWICImagingFactory,
    device: ID2D1Device1,
    control: Option<ID2D1PrintControl>,
}

impl Print {
    /// `printer`: a queue that writes to `path`, or `None` for our own XPS file.
    pub fn start(
        printer: Option<&str>,
        path: &str,
        raster_dpi: f32,
        choice: Choice,
    ) -> Result<Self> {
        unsafe {
            let ready = CoInitializeEx(None, COINIT_MULTITHREADED);
            if ready != RPC_E_CHANGED_MODE {
                ready.ok()?;
            }
            let mut d3d = None;
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_WARP,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut d3d),
                None,
                None,
            )?;
            let dxgi: IDXGIDevice = d3d.expect("a software device").cast()?;
            let factory: ID2D1Factory2 =
                D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
            let device: ID2D1Device1 = factory.CreateDevice(&dxgi)?;
            let wic: IWICImagingFactory =
                CoCreateInstance(&CLSID_WICImagingFactory2, None, CLSCTX_INPROC_SERVER)?;
            let target: IPrintDocumentPackageTarget = match printer {
                None => {
                    let factory: IXpsOMObjectFactory =
                        CoCreateInstance(&XpsOMObjectFactory, None, CLSCTX_INPROC_SERVER)?;
                    let file: IXpsDocumentPackageTarget = OwnFile {
                        factory,
                        path: path.into(),
                    }
                    .into();
                    OwnTarget(file).into()
                }
                Some(name) => {
                    let factory: IPrintDocumentPackageTargetFactory = CoCreateInstance(
                        &PrintDocumentPackageTargetFactory,
                        None,
                        CLSCTX_INPROC_SERVER,
                    )?;
                    let mode = STGM_CREATE | STGM_READWRITE | STGM_SHARE_DENY_WRITE;
                    let stream = SHCreateStreamOnFileEx(
                        &HSTRING::from(path),
                        mode.0,
                        FILE_ATTRIBUTE_NORMAL.0,
                        true,
                        None,
                    )?;
                    factory.CreateDocumentPackageTargetForPrintJob(
                        &HSTRING::from(name),
                        &HSTRING::from("print trial"),
                        &stream,
                        None,
                    )?
                }
            };
            let how = D2D1_PRINT_CONTROL_PROPERTIES {
                fontSubset: D2D1_PRINT_FONT_SUBSET_MODE_DEFAULT,
                rasterDPI: raster_dpi,
                colorSpace: D2D1_COLOR_SPACE_SRGB,
            };
            let base: &ID2D1Device = &device;
            let control = base.CreatePrintControl(&wic, &target, Some(&how))?;
            let draw = Draw::new(&device, &factory.cast()?, &wic, choice)?;
            Ok(Self {
                draw,
                wic,
                device,
                control: Some(control),
            })
        }
    }
    pub fn add(&mut self, list: ID2D1CommandList, size: Common::D2D_SIZE_F) -> Result<()> {
        let control = self.control.as_ref().expect("an open job");
        let done = unsafe { control.AddPage(&list, size, None, None, None) };
        drop(list);
        unsafe { self.device.ClearResources(0) };
        done
    }
    pub fn finish(&mut self) -> Result<()> {
        match self.control.take() {
            Some(control) => unsafe { control.Close() },
            None => Ok(()),
        }
    }

    /// The page as a PNG at a resolution, on white, for the version that prints pictures.
    pub fn picture(
        &self,
        list: &ID2D1CommandList,
        size: Common::D2D_SIZE_F,
        dpi: u32,
    ) -> Result<Vec<u8>> {
        let pixels = |length: f32| (length * dpi as f32 / 96.0).round() as u32;
        let size = Common::D2D_SIZE_U {
            width: pixels(size.width),
            height: pixels(size.height),
        };
        let mut how = D2D1_BITMAP_PROPERTIES1 {
            pixelFormat: Common::D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: Common::D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            dpiX: dpi as f32,
            dpiY: dpi as f32,
            bitmapOptions: D2D1_BITMAP_OPTIONS_TARGET,
            ..Default::default()
        };
        let mut rgb = Vec::with_capacity(size.width as usize * size.height as usize * 3);
        unsafe {
            let ctx: ID2D1DeviceContext1 = self
                .device
                .CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE)?;
            ctx.SetDpi(dpi as f32, dpi as f32);
            let target = ctx.CreateBitmap(size, None, 0, &how)?;
            ctx.SetTarget(&target);
            ctx.BeginDraw();
            ctx.Clear(Some(&Common::D2D1_COLOR_F {
                r: 1.0,
                g: 1.0,
                b: 1.0,
                a: 1.0,
            }));
            ctx.DrawImage(
                list,
                None,
                None,
                D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC,
                Common::D2D1_COMPOSITE_MODE_SOURCE_OVER,
            );
            ctx.EndDraw(None, None)?;
            how.bitmapOptions = D2D1_BITMAP_OPTIONS_CPU_READ | D2D1_BITMAP_OPTIONS_CANNOT_DRAW;
            let read = ctx.CreateBitmap(size, None, 0, &how)?;
            read.CopyFromBitmap(None, &target, None)?;
            let map = read.Map(D2D1_MAP_OPTIONS_READ)?;
            for y in 0..size.height as usize {
                let row = std::slice::from_raw_parts(
                    map.bits.add(y * map.pitch as usize),
                    size.width as usize * 4,
                );
                for &[b, g, r, _] in row.as_chunks::<4>().0 {
                    rgb.extend_from_slice(&[r, g, b]);
                }
            }
            read.Unmap()?;
        }
        let page = image::RgbImage::from_raw(size.width, size.height, rgb).expect("whole rows");
        let mut png = std::io::Cursor::new(Vec::new());
        page.write_to(&mut png, image::ImageFormat::Png)
            .expect("a picture in memory");
        Ok(png.into_inner())
    }

    /// Width, height, pixel format name and grey rows of a picture file.
    pub fn read_picture(&self, data: &[u8]) -> Result<(u32, u32, GUID, Vec<u8>)> {
        unsafe {
            let stream = self.wic.CreateStream()?;
            stream.InitializeFromMemory(data)?;
            let frame = self
                .wic
                .CreateDecoderFromStream(&stream, std::ptr::null(), WICDecodeMetadataCacheOnDemand)?
                .GetFrame(0)?;
            let (mut w, mut h) = (0, 0);
            frame.GetSize(&mut w, &mut h)?;
            let format = frame.GetPixelFormat()?;
            let grey = self.wic.CreateFormatConverter()?;
            grey.Initialize(
                &frame,
                &GUID_WICPixelFormat8bppGray,
                WICBitmapDitherTypeNone,
                None,
                0.0,
                WICBitmapPaletteTypeCustom,
            )?;
            let mut rows = vec![0; w as usize * h as usize];
            grey.CopyPixels(std::ptr::null(), w, &mut rows)?;
            Ok((w, h, format, rows))
        }
    }
}

/// Private bytes now, and the largest working set so far, in MiB.
pub fn memory() -> (usize, usize) {
    let mut counters = PROCESS_MEMORY_COUNTERS_EX {
        cb: size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
        ..Default::default()
    };
    let read = unsafe {
        GetProcessMemoryInfo(GetCurrentProcess(), (&raw mut counters).cast(), counters.cb)
    };
    if read.is_err() {
        return (0, 0);
    }
    (
        counters.PrivateUsage >> 20,
        counters.PeakWorkingSetSize >> 20,
    )
}
