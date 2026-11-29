//! Windows: PDF renderen met PDFium en afdrukken via GDI/Winspool. Alleen gecompileerd op Windows.
//! bron: Web2Print RS src/pdfium_print.rs (`submit_pdf`) en src/windows_print.rs (`enumerate_printers`),
//! teruggebracht tot: 1 exemplaar, kleur, enkelzijdig, papier = printerstandaard.
//! ponytail: niet getest op een echte Windows-printer (dev-omgeving is Linux); testen op een Windows Server met capture-wachtrij.
use anyhow::{Context, Result, bail};
use std::{ffi::c_void, path::Path, ptr, sync::Mutex};
use windows_sys::Win32::{
    Graphics::{
        Gdi::{
            BI_RGB, BITMAPINFO, CreateDCW, DEVMODEW, DIB_RGB_COLORS, DM_OUT_BUFFER, DeleteDC,
            GetDeviceCaps, HORZRES, SRCCOPY, StretchDIBits, VERTRES,
        },
        Printing::{
            ClosePrinter, DocumentPropertiesW, EnumPrintersW, GetDefaultPrinterW, OpenPrinterW,
            PRINTER_ENUM_LOCAL, PRINTER_HANDLE, PRINTER_INFO_2W,
        },
    },
    Storage::Xps::{AbortDoc, DOCINFOW, EndDoc, EndPage, StartDocW, StartPage},
};

type PdfDocument = *mut c_void;
type PdfPage = *mut c_void;
type PdfBitmap = *mut c_void;

// Gelinkt via build.rs (pdfium.dll naast de binary, SPEC §10.3).
unsafe extern "C" {
    fn FPDF_InitLibrary();
    fn FPDF_DestroyLibrary();
    fn FPDF_LoadMemDocument64(data: *const c_void, size: usize, password: *const i8)
    -> PdfDocument;
    fn FPDF_CloseDocument(document: PdfDocument);
    fn FPDF_GetPageCount(document: PdfDocument) -> i32;
    fn FPDF_LoadPage(document: PdfDocument, index: i32) -> PdfPage;
    fn FPDF_ClosePage(page: PdfPage);
    fn FPDF_GetPageWidthF(page: PdfPage) -> f32;
    fn FPDF_GetPageHeightF(page: PdfPage) -> f32;
    fn FPDFBitmap_Create(width: i32, height: i32, alpha: i32) -> PdfBitmap;
    fn FPDFBitmap_Destroy(bitmap: PdfBitmap);
    fn FPDFBitmap_FillRect(
        bitmap: PdfBitmap,
        left: i32,
        top: i32,
        width: i32,
        height: i32,
        color: u32,
    );
    fn FPDFBitmap_GetBuffer(bitmap: PdfBitmap) -> *mut c_void;
    fn FPDFBitmap_GetStride(bitmap: PdfBitmap) -> i32;
    fn FPDF_RenderPageBitmap(
        bitmap: PdfBitmap,
        page: PdfPage,
        start_x: i32,
        start_y: i32,
        size_x: i32,
        size_y: i32,
        rotate: i32,
        flags: i32,
    );
}

// PDFium is niet thread-safe.
static PDFIUM_LOCK: Mutex<()> = Mutex::new(());

fn wide(value: &str) -> Vec<u16> {
    value.encode_utf16().chain(Some(0)).collect()
}

struct PrinterHandle(PRINTER_HANDLE);
impl Drop for PrinterHandle {
    fn drop(&mut self) {
        if !self.0.Value.is_null() {
            unsafe { ClosePrinter(self.0) };
        }
    }
}

/// Standaard-DEVMODE van de driver (papier, kleur en zijden zoals de printer ze zelf instelt).
fn default_devmode(printer_name: &str) -> Result<Vec<usize>> {
    let name = wide(printer_name);
    let mut raw = PRINTER_HANDLE {
        Value: ptr::null_mut(),
    };
    if unsafe { OpenPrinterW(name.as_ptr(), &mut raw, ptr::null()) } == 0 {
        return Err(std::io::Error::last_os_error()).context("printer openen");
    }
    let printer = PrinterHandle(raw);
    let bytes = unsafe {
        DocumentPropertiesW(
            ptr::null_mut(),
            printer.0,
            name.as_ptr(),
            ptr::null_mut(),
            ptr::null(),
            0,
        )
    };
    if bytes <= 0 {
        bail!("printerdriver leverde geen DEVMODE");
    }
    let words = (bytes as usize).div_ceil(size_of::<usize>());
    let mut storage = vec![0usize; words];
    let devmode = storage.as_mut_ptr() as *mut DEVMODEW;
    if unsafe {
        DocumentPropertiesW(
            ptr::null_mut(),
            printer.0,
            name.as_ptr(),
            devmode,
            ptr::null(),
            DM_OUT_BUFFER,
        )
    } < 0
    {
        bail!("printerdriver kon standaard-DEVMODE niet leveren");
    }
    Ok(storage)
}

fn default_printer() -> Result<String> {
    let mut size = 0u32;
    unsafe { GetDefaultPrinterW(ptr::null_mut(), &mut size) };
    if size == 0 {
        bail!("geen standaardprinter ingesteld");
    }
    let mut buf = vec![0u16; size as usize];
    if unsafe { GetDefaultPrinterW(buf.as_mut_ptr(), &mut size) } == 0 {
        return Err(std::io::Error::last_os_error()).context("standaardprinter ophalen");
    }
    Ok(String::from_utf16_lossy(
        &buf[..(size as usize).saturating_sub(1)],
    ))
}

/// Leeg `printer_name` = standaardprinter.
pub fn submit_pdf(pdf: &Path, printer_name: &str) -> Result<u32> {
    let printer_name = &if printer_name.is_empty() {
        default_printer()?
    } else {
        printer_name.to_string()
    };
    let _guard = PDFIUM_LOCK
        .lock()
        .map_err(|_| anyhow::anyhow!("PDFium-lock beschadigd"))?;
    let bytes = std::fs::read(pdf).context("PDF lezen")?;
    let mut devmode = default_devmode(printer_name)?;
    let driver = wide("WINSPOOL");
    let printer = wide(printer_name);
    let hdc = unsafe {
        CreateDCW(
            driver.as_ptr(),
            printer.as_ptr(),
            ptr::null(),
            devmode.as_mut_ptr() as *const DEVMODEW,
        )
    };
    if hdc.is_null() {
        return Err(std::io::Error::last_os_error()).context("printer-DC openen");
    }
    let doc_name = wide("Crovus");
    let doc_info = DOCINFOW {
        cbSize: size_of::<DOCINFOW>() as i32,
        lpszDocName: doc_name.as_ptr(),
        lpszOutput: ptr::null(),
        lpszDatatype: ptr::null(),
        fwType: 0,
    };
    unsafe { FPDF_InitLibrary() };
    let document = unsafe { FPDF_LoadMemDocument64(bytes.as_ptr() as _, bytes.len(), ptr::null()) };
    if document.is_null() {
        unsafe {
            FPDF_DestroyLibrary();
            DeleteDC(hdc)
        };
        bail!("PDFium kon de PDF niet openen");
    }
    let outcome = (|| -> Result<u32> {
        let page_count = unsafe { FPDF_GetPageCount(document) };
        if page_count <= 0 {
            bail!("PDF bevat geen pagina's");
        }
        let job_id = unsafe { StartDocW(hdc, &doc_info) };
        if job_id <= 0 {
            return Err(std::io::Error::last_os_error()).context("StartDocW");
        }
        let printed = (|| -> Result<()> {
            let dc_w = unsafe { GetDeviceCaps(hdc, HORZRES as i32) };
            let dc_h = unsafe { GetDeviceCaps(hdc, VERTRES as i32) };
            if dc_w <= 0 || dc_h <= 0 {
                bail!("printerdriver rapporteert geen afdrukbaar gebied");
            }
            for index in 0..page_count {
                let page = unsafe { FPDF_LoadPage(document, index) };
                if page.is_null() {
                    bail!("PDFium kon pagina {} niet laden", index + 1);
                }
                let r = (|| -> Result<()> {
                    let (pw, ph) = unsafe { (FPDF_GetPageWidthF(page), FPDF_GetPageHeightF(page)) };
                    let (px_w, px_h) = (
                        (pw / 72.0 * 300.0).round() as i32,
                        (ph / 72.0 * 300.0).round() as i32,
                    );
                    if px_w <= 0 || px_h <= 0 || px_w as i64 * px_h as i64 > 45_000_000 {
                        bail!("ongeldige of te grote PDF-pagina {}", index + 1);
                    }
                    let bitmap = unsafe { FPDFBitmap_Create(px_w, px_h, 0) };
                    if bitmap.is_null() {
                        bail!("PDFium-bitmapallocatie faalde");
                    }
                    let r = (|| -> Result<()> {
                        unsafe {
                            FPDFBitmap_FillRect(bitmap, 0, 0, px_w, px_h, 0xFFFF_FFFF);
                            FPDF_RenderPageBitmap(bitmap, page, 0, 0, px_w, px_h, 0, 0x01 | 0x02) // annotaties + LCD-tekst uit
                        };
                        let stride = unsafe { FPDFBitmap_GetStride(bitmap) };
                        let buffer = unsafe { FPDFBitmap_GetBuffer(bitmap) };
                        if buffer.is_null() || stride < px_w * 4 {
                            bail!("PDFium leverde geen geldige bitmap");
                        }
                        let scale = (dc_w as f64 / px_w as f64).min(dc_h as f64 / px_h as f64);
                        let (out_w, out_h) = (
                            (px_w as f64 * scale).round() as i32,
                            (px_h as f64 * scale).round() as i32,
                        );
                        let (x, y) = ((dc_w - out_w) / 2, (dc_h - out_h) / 2);
                        let mut info = BITMAPINFO::default();
                        info.bmiHeader.biSize =
                            size_of::<windows_sys::Win32::Graphics::Gdi::BITMAPINFOHEADER>() as u32;
                        info.bmiHeader.biWidth = px_w;
                        info.bmiHeader.biHeight = -px_h;
                        info.bmiHeader.biPlanes = 1;
                        info.bmiHeader.biBitCount = 32;
                        info.bmiHeader.biCompression = BI_RGB;
                        if unsafe { StartPage(hdc) } <= 0 {
                            return Err(std::io::Error::last_os_error()).context("StartPage");
                        }
                        let drawn = unsafe {
                            StretchDIBits(
                                hdc,
                                x,
                                y,
                                out_w,
                                out_h,
                                0,
                                0,
                                px_w,
                                px_h,
                                buffer,
                                &info,
                                DIB_RGB_COLORS,
                                SRCCOPY,
                            )
                        };
                        if drawn == 0 {
                            unsafe { EndPage(hdc) };
                            return Err(std::io::Error::last_os_error()).context("StretchDIBits");
                        }
                        if unsafe { EndPage(hdc) } <= 0 {
                            return Err(std::io::Error::last_os_error()).context("EndPage");
                        }
                        Ok(())
                    })();
                    unsafe { FPDFBitmap_Destroy(bitmap) };
                    r
                })();
                unsafe { FPDF_ClosePage(page) };
                r?;
            }
            Ok(())
        })();
        match printed {
            Ok(()) => {
                if unsafe { EndDoc(hdc) } <= 0 {
                    return Err(std::io::Error::last_os_error()).context("EndDoc");
                }
                Ok(job_id as u32)
            }
            Err(e) => {
                unsafe { AbortDoc(hdc) };
                Err(e)
            }
        }
    })();
    unsafe {
        FPDF_CloseDocument(document);
        FPDF_DestroyLibrary();
        DeleteDC(hdc)
    };
    outcome
}

pub fn list_printers() -> Result<Vec<String>> {
    use std::slice;
    unsafe fn wide_to_string(p: *const u16) -> String {
        if p.is_null() {
            return String::new();
        }
        let mut n = 0usize;
        while unsafe { *p.add(n) } != 0 {
            n += 1;
        }
        String::from_utf16_lossy(unsafe { slice::from_raw_parts(p, n) })
    }
    let (mut needed, mut returned) = (0u32, 0u32);
    unsafe {
        EnumPrintersW(
            PRINTER_ENUM_LOCAL,
            ptr::null(),
            2,
            ptr::null_mut(),
            0,
            &mut needed,
            &mut returned,
        )
    };
    if needed == 0 {
        return Ok(Vec::new());
    }
    let mut buffer = vec![0u8; needed as usize];
    if unsafe {
        EnumPrintersW(
            PRINTER_ENUM_LOCAL,
            ptr::null(),
            2,
            buffer.as_mut_ptr(),
            needed,
            &mut needed,
            &mut returned,
        )
    } == 0
    {
        return Err(std::io::Error::last_os_error()).context("Windows-wachtrijen inventariseren");
    }
    let entries = unsafe {
        slice::from_raw_parts(buffer.as_ptr() as *const PRINTER_INFO_2W, returned as usize)
    };
    Ok(entries
        .iter()
        .filter_map(|i| {
            let name = unsafe { wide_to_string(i.pPrinterName) };
            let port = unsafe { wide_to_string(i.pPortName) };
            // PORTPROMPT: vraagt interactief om een bestandsnaam; een achtergrondproces blijft daar op hangen.
            (!name.is_empty() && !port.trim().eq_ignore_ascii_case("PORTPROMPT:")).then_some(name)
        })
        .collect())
}
