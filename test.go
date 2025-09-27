package main

import (
	"fmt"
	"image"
	"image/color"
	"image/draw"
	"image/png"
	"math"
	"os"

	"fyne.io/fyne/v2"
	"fyne.io/fyne/v2/app"
	"fyne.io/fyne/v2/canvas"
	"fyne.io/fyne/v2/driver/desktop"
	"fyne.io/fyne/v2/widget"
	"github.com/kbinani/screenshot"
)

// Selection is a custom widget that captures mouse events and draws a selection rectangle.
type Selection struct {
	widget.BaseWidget

	start    fyne.Position
	end      fyne.Position
	dragging bool

	rect   *canvas.Rectangle
	screen image.Image

	// done closes when user finished selection; out contains the selected image (may be nil if canceled)
	done   chan struct{}
	outImg image.Image
}

func NewSelection(screen image.Image) *Selection {
	s := &Selection{
		screen: screen,
		done:   make(chan struct{}),
	}
	s.ExtendBaseWidget(s) // register as a widget
	return s
}

// CreateRenderer constructs rectangle used to show the selection.
func (s *Selection) CreateRenderer() fyne.WidgetRenderer {
	s.rect = canvas.NewRectangle(color.NRGBA{R: 0, G: 120, B: 255, A: 80}) // translucent blue
	s.rect.Hide()                                                          // hidden until dragging begins
	objs := []fyne.CanvasObject{s.rect}
	return &selRenderer{sel: s, rect: s.rect, objects: objs}
}

// Desktop mouse callbacks (so this widget receives mouse events).
func (s *Selection) MouseDown(me *desktop.MouseEvent) {
	s.dragging = true
	s.start = me.Position
	s.end = me.Position
	s.Refresh()
}

func (s *Selection) MouseMoved(me *desktop.MouseEvent) {
	if s.dragging {
		s.end = me.Position
		s.Refresh()
	}
}

func (s *Selection) MouseUp(me *desktop.MouseEvent) {
	if !s.dragging {
		return
	}
	s.end = me.Position
	s.dragging = false

	// compute integer rectangle
	x1 := int(math.Min(float64(s.start.X), float64(s.end.X)))
	y1 := int(math.Min(float64(s.start.Y), float64(s.end.Y)))
	x2 := int(math.Max(float64(s.start.X), float64(s.end.X)))
	y2 := int(math.Max(float64(s.start.Y), float64(s.end.Y)))

	// clamp to screen bounds
	b := s.screen.Bounds()
	if x1 < b.Min.X {
		x1 = b.Min.X
	}
	if y1 < b.Min.Y {
		y1 = b.Min.Y
	}
	if x2 > b.Max.X {
		x2 = b.Max.X
	}
	if y2 > b.Max.Y {
		y2 = b.Max.Y
	}

	if x2 <= x1 || y2 <= y1 {
		// nothing selected -> close without image
		close(s.done)
		return
	}

	// Ensure we have an *image.RGBA to use SubImage reliably
	rgba := toRGBA(s.screen)
	selRect := image.Rect(x1, y1, x2, y2).Sub(rgba.Bounds().Min) // Sub with respect to rgba origin (usually 0,0)
	// NOTE: with simple CaptureDisplay(0) the bounds will usually be (0,0)-(w,h); above handles typical cases

	cropped := rgba.SubImage(selRect)
	s.outImg = cropped
	close(s.done)
	s.Refresh()
}

// renderer for the selection widget
type selRenderer struct {
	sel     *Selection
	rect    *canvas.Rectangle
	objects []fyne.CanvasObject
}

func (r *selRenderer) Layout(size fyne.Size) {
	if r.sel.dragging {
		x1 := float32(math.Min(float64(r.sel.start.X), float64(r.sel.end.X)))
		y1 := float32(math.Min(float64(r.sel.start.Y), float64(r.sel.end.Y)))
		x2 := float32(math.Max(float64(r.sel.start.X), float64(r.sel.end.X)))
		y2 := float32(math.Max(float64(r.sel.start.Y), float64(r.sel.end.Y)))

		r.rect.Move(fyne.NewPos(x1, y1))
		r.rect.Resize(fyne.NewSize(x2-x1, y2-y1))
		r.rect.Show()
	} else {
		r.rect.Hide()
	}
}

func (r *selRenderer) MinSize() fyne.Size { return fyne.NewSize(10, 10) }
func (r *selRenderer) Refresh() {
	// Layout with current canvas size to update rectangle position/size
	r.Layout(r.sel.Size())
	canvas.Refresh(r.rect)
}
func (r *selRenderer) Objects() []fyne.CanvasObject { return r.objects }
func (r *selRenderer) Destroy()                     {}

// toRGBA ensures we have an *image.RGBA (so SubImage behaves predictably)
func toRGBA(img image.Image) *image.RGBA {
	if rgba, ok := img.(*image.RGBA); ok {
		return rgba
	}
	b := img.Bounds()
	rgba := image.NewRGBA(b)
	draw.Draw(rgba, b, img, b.Min, draw.Src)
	return rgba
}

func main() {
	// Capture primary display (0). For a simple cross-platform tool this is usually acceptable.
	// If you need multi-monitor selection, you'll need to stitch displays and ensure the Fyne window covers the same coords.
	img, err := screenshot.CaptureDisplay(0)
	if err != nil {
		fmt.Println("failed to capture screen:", err)
		return
	}

	a := app.NewWithID("com.wonsnap.screenshot")
	w := a.NewWindow("Select area")
	w.SetFullScreen(true)

	sel := NewSelection(img)
	// The selection widget implements desktop.Mouseable so it receives mouse events.
	w.SetContent(sel)

	// show window and wait for selection
	w.Show()

	<-sel.done // wait until user releases mouse (or cancels)

	// save if any image produced
	if sel.outImg != nil {
		f, err := os.Create("selection.png")
		if err != nil {
			fmt.Println("failed to create file:", err)
		} else {
			defer f.Close()
			if err := png.Encode(f, sel.outImg); err != nil {
				fmt.Println("failed to encode PNG:", err)
			} else {
				fmt.Println("Saved selection.png")
			}
		}
	} else {
		fmt.Println("No selection made.")
	}

	// close app
	a.Quit()
}
