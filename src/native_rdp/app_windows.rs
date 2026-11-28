use super::{
    graphics::{Graphics, Rect},
    input, invalid, mcs, rail, tls,
    transport::Deadline,
    windows::Windows,
    x11::{self, WindowEvent},
};
use std::collections::{btree_map::Entry, BTreeMap, BTreeSet};
use std::io;

pub struct AppWindows<'a> {
    display: &'a x11::Connection,
    surfaces: BTreeMap<u32, Surface<'a>>,
    revision: Option<u64>,
    focused: Option<u32>,
    input: input::Queue,
    share: u32,
}

struct Surface<'a> {
    window: x11::Window<'a>,
    revision: u64,
    regions: Vec<Rect>,
    repaint: bool,
}

impl<'a> AppWindows<'a> {
    pub fn new(display: &'a x11::Connection, rendering: &rail::Rendering) -> Self {
        Self {
            display,
            surfaces: BTreeMap::new(),
            revision: None,
            focused: None,
            input: input::Queue::new(rendering.display.input_flags),
            share: rendering.display.share_id,
        }
    }

    pub fn service(
        &mut self,
        stream: &mut tls::Stream,
        joined: &mcs::Joined,
        rail: &mut rail::Client,
        channel: u16,
        deadline: Deadline,
    ) -> io::Result<()> {
        let (windows, rendering) = rail
            .render_state()
            .ok_or_else(|| invalid("missing RemoteApp framebuffer"))?;
        self.synchronize(windows, rendering.graphics.bounds)?;
        stream.set_deadline(deadline);
        for _ in 0..self.display.pending().min(128) {
            if let Some((window, event)) = self.display.next_event() {
                self.event(window, event, stream, joined, rail, channel)?;
            }
        }
        self.input.send(stream, joined, self.share)?;
        let (_, rendering) = rail
            .render_state()
            .ok_or_else(|| invalid("missing RemoteApp framebuffer"))?;
        self.paint(&mut rendering.graphics);
        Ok(())
    }

    fn synchronize(&mut self, windows: &Windows, bounds: Rect) -> io::Result<()> {
        if self.revision == Some(windows.revision()) {
            return Ok(());
        }
        let mut mapped = BTreeSet::new();
        for (id, revision, geometry, closing) in windows.geometries() {
            let viewport = match geometry.viewport() {
                Some(viewport) if viewport.framebuffer_rect().intersect(bounds).is_some() => {
                    viewport
                }
                _ => continue,
            };
            mapped.insert(id);
            match self.surfaces.entry(id) {
                Entry::Occupied(mut entry) if entry.get().revision != revision => {
                    let surface = entry.get_mut();
                    let title = format!("RemoteApp {:#x}", id);
                    surface
                        .window
                        .set_title(geometry.title_text().unwrap_or(&title))?;
                    let moved = surface.window.viewport() != viewport;
                    if moved {
                        surface.window.configure(viewport);
                    }
                    let regions = geometry.regions(viewport, bounds);
                    if moved || regions != surface.regions {
                        surface.window.clear();
                    }
                    surface.regions = regions;
                    surface.revision = revision;
                    surface.repaint = true;
                }
                Entry::Vacant(entry) if !closing => {
                    let title = format!("RemoteApp {:#x}", id);
                    let window = self.display.window(
                        bounds,
                        viewport,
                        geometry.title_text().unwrap_or(&title),
                        false,
                    )?;
                    entry.insert(Surface {
                        window,
                        revision,
                        regions: geometry.regions(viewport, bounds),
                        repaint: true,
                    });
                }
                _ => {}
            }
        }
        self.surfaces.retain(|id, _| mapped.contains(id));
        if self
            .focused
            .map_or(false, |id| !self.surfaces.contains_key(&id))
        {
            self.focused = None;
            self.input.release_all();
        }
        self.revision = Some(windows.revision());
        Ok(())
    }

    fn event(
        &mut self,
        window: x11::Xid,
        event: WindowEvent,
        stream: &mut tls::Stream,
        joined: &mcs::Joined,
        rail: &mut rail::Client,
        channel: u16,
    ) -> io::Result<()> {
        let (id, surface) = match self
            .surfaces
            .iter_mut()
            .find(|(_, surface)| surface.window.id() == window)
        {
            Some((&id, surface)) => (id, surface),
            None => return Ok(()),
        };
        match event {
            WindowEvent::Expose => surface.repaint = true,
            WindowEvent::Destroyed | WindowEvent::Close => {
                if matches!(event, WindowEvent::Destroyed) {
                    surface.window.destroyed();
                }
                self.input.send(stream, joined, self.share)?;
                rail.close_window(stream, joined, channel, id)?;
                if matches!(event, WindowEvent::Destroyed) {
                    self.surfaces.remove(&id);
                    if self.focused == Some(id) {
                        self.focused = None;
                        self.input.release_all();
                    }
                }
            }
            WindowEvent::Focus(true) if self.focused != Some(id) => {
                if let Some(previous) = self.focused.replace(id) {
                    self.input.release_all();
                    self.input.send(stream, joined, self.share)?;
                    rail.activate_window(stream, joined, channel, previous, false)?;
                } else {
                    self.input.send(stream, joined, self.share)?;
                }
                rail.activate_window(stream, joined, channel, id, true)?;
                surface.window.input(event, &mut self.input);
            }
            WindowEvent::Focus(false) if self.focused == Some(id) => {
                self.focused = None;
                surface.window.input(event, &mut self.input);
                self.input.send(stream, joined, self.share)?;
                rail.activate_window(stream, joined, channel, id, false)?;
            }
            WindowEvent::Key { .. } if self.focused != Some(id) => {}
            WindowEvent::Focus(_) => {}
            _ => surface.window.input(event, &mut self.input),
        }
        Ok(())
    }

    fn paint(&mut self, graphics: &mut Graphics) {
        let damage = graphics.take_damage();
        for surface in self.surfaces.values_mut() {
            let repaint = if std::mem::take(&mut surface.repaint) {
                Some(graphics.bounds)
            } else {
                damage
            };
            if let Some(repaint) = repaint {
                for &region in &surface.regions {
                    if let Some(region) = region.intersect(repaint) {
                        surface.window.present(&graphics.pixels, region);
                    }
                }
            }
        }
    }
}
