package main

import (
	"image"
	"math"
	"unsafe"

	"github.com/go-gl/gl/v4.1-core/gl"
	"github.com/go-gl/glfw/v3.3/glfw"
	"golang.org/x/image/font"
	"golang.org/x/image/font/basicfont"
	"golang.org/x/image/math/fixed"
)

// Helper functions for math
func cos(x float64) float64 { return math.Cos(x) }
func sin(x float64) float64 { return math.Sin(x) }

// AnnotationType represents different annotation types
type AnnotationType int

const (
	AnnotationNone AnnotationType = iota
	AnnotationText
	AnnotationRect
	AnnotationCircle
	AnnotationArrow
)

// Annotation represents a drawing annotation
type Annotation struct {
	Type  AnnotationType
	Start image.Point
	End   image.Point
	Text  string
	Color [4]float32 // RGBA
}

// EditorWindow represents a window for editing screenshots
type EditorWindow struct {
	window               *glfw.Window
	program              uint32
	images               []ImageLayer
	annotations          []Annotation
	canvasOffset         image.Point
	dragging             bool
	lastMousePos         image.Point
	scale                float32
	draggingImage        int         // Index of image being dragged, -1 if none
	dragOffset           image.Point // Offset from image corner to mouse
	currentTool          AnnotationType
	drawingAnnotation    bool
	currentAnnotation    Annotation
	textInput            bool
	textBuffer           string
	activeTextAnnotation int // Index of text annotation being edited, -1 if none
	fontFace             font.Face
	fontSize             float64
}

// ImageLayer represents a single screenshot layer in the editor
type ImageLayer struct {
	texture uint32
	pos     image.Point
	size    image.Point
	image   *image.RGBA
}

// NewEditorWindow creates a new window for editing screenshots
func NewEditorWindow() (*EditorWindow, error) {
	// Create a window
	glfw.WindowHint(glfw.Decorated, glfw.True)
	glfw.WindowHint(glfw.TransparentFramebuffer, glfw.False)
	glfw.WindowHint(glfw.Floating, glfw.False)
	glfw.WindowHint(glfw.Resizable, glfw.True)

	window, err := glfw.CreateWindow(1024, 768, "Screenshot Collection Editor", nil, nil)
	if err != nil {
		return nil, err
	}

	editor := &EditorWindow{
		window:               window,
		images:               make([]ImageLayer, 0),
		annotations:          make([]Annotation, 0),
		scale:                0.5, // Start with smaller scale
		canvasOffset:         image.Point{X: 0, Y: 0},
		draggingImage:        -1,
		currentTool:          AnnotationNone,
		activeTextAnnotation: -1,
		fontSize:             16,
	}

	window.MakeContextCurrent()

	// Setup shaders for the editor
	program, err := setupEditorShaders()
	if err != nil {
		return nil, err
	}
	editor.program = program

	// Setup input callbacks
	window.SetScrollCallback(editor.handleScroll)
	window.SetMouseButtonCallback(editor.handleMouseButton)
	window.SetCursorPosCallback(editor.handleCursorPos)
	window.SetKeyCallback(editor.handleKey)
	window.SetCharCallback(editor.handleChar)
	window.SetSizeCallback(func(w *glfw.Window, width, height int) {
		gl.Viewport(0, 0, int32(width), int32(height))
	})

	return editor, nil
}

func (e *EditorWindow) AddImage(img *image.RGBA) {
	// Ensure we have current context
	e.window.MakeContextCurrent()

	// Create OpenGL texture with unique ID
	var texture uint32
	gl.GenTextures(1, &texture)
	gl.BindTexture(gl.TEXTURE_2D, texture)

	// Set texture parameters
	gl.TexParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_S, gl.CLAMP_TO_EDGE)
	gl.TexParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_T, gl.CLAMP_TO_EDGE)
	gl.TexParameteri(gl.TEXTURE_2D, gl.TEXTURE_MIN_FILTER, gl.LINEAR)
	gl.TexParameteri(gl.TEXTURE_2D, gl.TEXTURE_MAG_FILTER, gl.LINEAR)

	// Upload fresh image data to GPU
	gl.TexImage2D(
		gl.TEXTURE_2D,
		0,
		gl.RGBA,
		int32(img.Bounds().Dx()),
		int32(img.Bounds().Dy()),
		0,
		gl.RGBA,
		gl.UNSIGNED_BYTE,
		gl.Ptr(img.Pix),
	)

	// Unbind texture to prevent interference
	gl.BindTexture(gl.TEXTURE_2D, 0)

	// Add new layer at center with slight offset for multiple images
	offset := len(e.images) * 50
	layer := ImageLayer{
		texture: texture,
		pos:     image.Point{X: 50 + offset, Y: 50 + offset},
		size:    image.Point{img.Bounds().Dx(), img.Bounds().Dy()},
		image:   img,
	}

	e.images = append(e.images, layer)
}

// Move image to front when selected
func (e *EditorWindow) moveImageToFront(index int) {
	if index < 0 || index >= len(e.images) {
		return
	}
	// Move selected image to end of slice (renders last = on top)
	selected := e.images[index]
	e.images = append(e.images[:index], e.images[index+1:]...)
	e.images = append(e.images, selected)
	e.draggingImage = len(e.images) - 1 // Update index to new position
}

func (e *EditorWindow) Run() {
	// Draw toolbar background
	e.drawToolbar()

	// Draw all screenshot images first
	gl.UseProgram(e.program)
	for _, layer := range e.images {
		e.drawImage(layer)
	}

	// Draw annotations
	for _, annotation := range e.annotations {
		e.drawAnnotation(annotation)
	}

	// Draw current annotation being drawn
	if e.drawingAnnotation {
		e.drawAnnotation(e.currentAnnotation)
	}

	// Swap buffers to show the rendered frame
	e.window.SwapBuffers()
}

func (e *EditorWindow) drawImage(layer ImageLayer) {
	gl.UseProgram(e.program)

	// Calculate screen position with canvas offset and scale
	screenX := (float32(layer.pos.X) + float32(e.canvasOffset.X)) * e.scale
	screenY := (float32(layer.pos.Y) + float32(e.canvasOffset.Y)) * e.scale
	screenW := float32(layer.size.X) * e.scale
	screenH := float32(layer.size.Y) * e.scale

	// Convert to normalized device coordinates (-1 to 1)
	w, h := e.window.GetSize()
	x1 := (screenX/float32(w))*2.0 - 1.0
	y1 := 1.0 - (screenY/float32(h))*2.0
	x2 := ((screenX+screenW)/float32(w))*2.0 - 1.0
	y2 := 1.0 - ((screenY+screenH)/float32(h))*2.0

	// Set shader to use texture mode
	useTextureLoc := gl.GetUniformLocation(e.program, gl.Str("useTexture\x00"))
	gl.Uniform1i(useTextureLoc, 1)

	vertices := []float32{
		x1, y1, 0.0, 0.0,
		x2, y1, 1.0, 0.0,
		x2, y2, 1.0, 1.0,
		x1, y1, 0.0, 0.0,
		x2, y2, 1.0, 1.0,
		x1, y2, 0.0, 1.0,
	}

	var vao, vbo uint32
	gl.GenVertexArrays(1, &vao)
	gl.BindVertexArray(vao)
	gl.GenBuffers(1, &vbo)
	gl.BindBuffer(gl.ARRAY_BUFFER, vbo)
	gl.BufferData(gl.ARRAY_BUFFER, len(vertices)*4, gl.Ptr(vertices), gl.STATIC_DRAW)

	vertAttrib := uint32(gl.GetAttribLocation(e.program, gl.Str("vert\x00")))
	texCoordAttrib := uint32(gl.GetAttribLocation(e.program, gl.Str("texCoord\x00")))

	gl.EnableVertexAttribArray(vertAttrib)
	gl.VertexAttribPointer(vertAttrib, 2, gl.FLOAT, false, 16, gl.PtrOffset(0))
	gl.EnableVertexAttribArray(texCoordAttrib)
	gl.VertexAttribPointer(texCoordAttrib, 2, gl.FLOAT, false, 16, gl.PtrOffset(8))

	gl.BindTexture(gl.TEXTURE_2D, layer.texture)
	gl.DrawArrays(gl.TRIANGLES, 0, 6)

	gl.DeleteBuffers(1, &vbo)
	gl.DeleteVertexArrays(1, &vao)
}

func (e *EditorWindow) handleScroll(_ *glfw.Window, _, yoff float64) {
	const zoomFactor = 0.1
	e.scale += float32(yoff) * zoomFactor
	if e.scale < 0.1 {
		e.scale = 0.1
	}
	if e.scale > 5.0 {
		e.scale = 5.0
	}
}

func (e *EditorWindow) handleMouseButton(_ *glfw.Window, button glfw.MouseButton, action glfw.Action, _ glfw.ModifierKey) {
	if button == glfw.MouseButtonLeft {
		x, y := e.window.GetCursorPos()

		// Check if click is in toolbar area (top 40 pixels)
		if y <= 40 && action == glfw.Press {
			e.handleToolbarClick(int(x))
			return
		}

		if action == glfw.Press {
			mousePos := image.Point{X: int(x), Y: int(y) - 40} // Adjust for toolbar height
			e.lastMousePos = image.Point{X: int(x), Y: int(y)}

			// Handle annotation tools (only if below toolbar)
			if y > 40 && e.currentTool != AnnotationNone {
				canvasPos := e.screenToCanvas(mousePos)
				if e.currentTool == AnnotationText {
					// Check if clicking on existing text to edit
					for i, annotation := range e.annotations {
						if annotation.Type == AnnotationText {
							textScreenPos := e.canvasToScreen(annotation.Start)
							textWidth := e.getTextWidth(annotation.Text)
							if mousePos.X >= textScreenPos.X && mousePos.X <= textScreenPos.X+textWidth &&
							   mousePos.Y >= textScreenPos.Y+15 && mousePos.Y <= textScreenPos.Y+30 {
								// Edit existing text
								e.currentAnnotation = e.annotations[i]
								e.textBuffer = annotation.Text
								e.textInput = true
								e.drawingAnnotation = true
								e.activeTextAnnotation = i
								return
							}
						}
					}
					// Finish any existing text input first
					if e.textInput {
						e.currentAnnotation.Text = e.textBuffer
						if e.activeTextAnnotation >= 0 {
							e.annotations[e.activeTextAnnotation] = e.currentAnnotation
						} else {
							e.annotations = append(e.annotations, e.currentAnnotation)
						}
						e.activeTextAnnotation = -1
					}
					// Start new text input
					e.currentAnnotation = Annotation{
						Type:  AnnotationText,
						Start: canvasPos,
						End:   canvasPos,
						Text:  "",
						Color: [4]float32{1.0, 0.0, 0.0, 1.0},
					}
					e.textInput = true
					e.textBuffer = ""
					e.drawingAnnotation = true
					e.activeTextAnnotation = -1
				} else {
					// Start drawing annotation
					e.currentAnnotation = Annotation{
						Type:  e.currentTool,
						Start: canvasPos,
						End:   canvasPos,
						Color: [4]float32{1.0, 0.0, 0.0, 1.0}, // Red
					}
					e.drawingAnnotation = true
				}
				return
			}

			// Check if clicking on an image (reverse order for top-most)
			for i := len(e.images) - 1; i >= 0; i-- {
				layer := e.images[i]
				screenX := int((float32(layer.pos.X) + float32(e.canvasOffset.X)) * e.scale)
				screenY := int((float32(layer.pos.Y) + float32(e.canvasOffset.Y)) * e.scale)
				screenW := int(float32(layer.size.X) * e.scale)
				screenH := int(float32(layer.size.Y) * e.scale)

				if mousePos.X >= screenX && mousePos.X <= screenX+screenW &&
					mousePos.Y >= screenY && mousePos.Y <= screenY+screenH {
					// Move clicked image to front
					e.moveImageToFront(i)
					e.dragOffset = image.Point{
						X: mousePos.X - screenX,
						Y: mousePos.Y - screenY,
					}
					return
				}
			}

			// No image clicked, start canvas dragging
			e.dragging = true
		} else if action == glfw.Release {
			// Finish annotation drawing
			if e.drawingAnnotation && !e.textInput {
				e.annotations = append(e.annotations, e.currentAnnotation)
				e.drawingAnnotation = false
			}
			e.dragging = false
			e.draggingImage = -1
		}
	}
}

func (e *EditorWindow) handleCursorPos(_ *glfw.Window, xpos, ypos float64) {
	newPos := image.Point{X: int(xpos), Y: int(ypos)}
	delta := newPos.Sub(e.lastMousePos)

	if e.drawingAnnotation {
		// Update annotation end point (adjust for toolbar)
		adjustedPos := image.Point{X: int(xpos), Y: int(ypos) - 40}
		e.currentAnnotation.End = e.screenToCanvas(adjustedPos)
	} else if e.draggingImage >= 0 {
		// Drag individual image
		screenPos := newPos.Sub(e.dragOffset)
		canvasPos := image.Point{
			X: int(float32(screenPos.X)/e.scale) - e.canvasOffset.X,
			Y: int(float32(screenPos.Y)/e.scale) - e.canvasOffset.Y,
		}
		e.images[e.draggingImage].pos = canvasPos
	} else if e.dragging {
		// Pan canvas
		e.canvasOffset = e.canvasOffset.Add(delta)
	}

	e.lastMousePos = newPos
}

func (e *EditorWindow) handleKey(w *glfw.Window, key glfw.Key, _ int, action glfw.Action, _ glfw.ModifierKey) {
	if action == glfw.Press {
		if e.textInput {
			switch key {
			case glfw.KeyEnter:
				// Finish text input
				e.currentAnnotation.Text = e.textBuffer
				if e.activeTextAnnotation >= 0 {
					e.annotations[e.activeTextAnnotation] = e.currentAnnotation
				} else {
					e.annotations = append(e.annotations, e.currentAnnotation)
				}
				e.textInput = false
				e.drawingAnnotation = false
				e.textBuffer = ""
				e.activeTextAnnotation = -1
			case glfw.KeyEscape:
				// Cancel text input
				e.textInput = false
				e.drawingAnnotation = false
				e.textBuffer = ""
				e.activeTextAnnotation = -1
			case glfw.KeyBackspace:
				if len(e.textBuffer) > 0 {
					e.textBuffer = e.textBuffer[:len(e.textBuffer)-1]
				}
			}
		} else {
			switch key {
			case glfw.KeyEscape:
				w.SetShouldClose(true)
			case glfw.KeyN: // Press 'N' to take new screenshot
				w.SetUserPointer(unsafe.Pointer(&struct{ takeNewScreenshot bool }{true}))
			}
		}
	}
}

func (e *EditorWindow) handleChar(w *glfw.Window, char rune) {
	if e.textInput {
		e.textBuffer += string(char)
		// Update the current annotation text for immediate visual feedback
		e.currentAnnotation.Text = e.textBuffer
	}
}

// Draw toolbar at top of window
func (e *EditorWindow) drawToolbar() {
	const (
		toolbarHeight = 40
		buttonWidth   = 80
		buttonHeight  = 30
		buttonMargin  = 5
	)

	windowWidth, _ := e.window.GetSize()
	mouseX, mouseY := e.window.GetCursorPos()

	// Draw toolbar background
	gl.UseProgram(e.program)
	useTextureLoc := gl.GetUniformLocation(e.program, gl.Str("useTexture\x00"))
	gl.Uniform1i(useTextureLoc, 0)
	colorLoc := gl.GetUniformLocation(e.program, gl.Str("color\x00"))
	gl.Uniform4f(colorLoc, 0.3, 0.3, 0.3, 1.0) // Dark gray background
	e.drawRect(0, 0, windowWidth, toolbarHeight)

	// Define toolbar buttons
	buttons := []struct {
		name string
		tool AnnotationType
	}{
		{"Select", AnnotationNone},
		{"Text", AnnotationText},
		{"Rect", AnnotationRect},
		{"Circle", AnnotationCircle},
		{"Arrow", AnnotationArrow},
		{"Add Image", AnnotationNone}, // Special button for new screenshot
	}

	// Draw buttons
	for i, btn := range buttons {
		buttonX := buttonMargin + i*(buttonWidth+buttonMargin)
		buttonY := (toolbarHeight - buttonHeight) / 2

		// Check if mouse is over this button
		isMouseOver := mouseX >= float64(buttonX) && mouseX <= float64(buttonX+buttonWidth) &&
			mouseY >= float64(buttonY) && mouseY <= float64(buttonY+buttonHeight)

		// Check if this tool is currently selected
		isSelected := (btn.tool == e.currentTool) || (btn.name == "Add Image" && i == len(buttons)-1)

		// Set button color
		if isSelected {
			gl.Uniform4f(colorLoc, 0.2, 0.5, 0.9, 1.0) // Blue for selected
		} else if isMouseOver {
			gl.Uniform4f(colorLoc, 0.5, 0.5, 0.5, 1.0) // Light gray for hover
		} else {
			gl.Uniform4f(colorLoc, 0.4, 0.4, 0.4, 1.0) // Medium gray for normal
		}

		// Draw button background
		e.drawRect(buttonX, buttonY, buttonWidth, buttonHeight)

		// Draw button border
		gl.Uniform4f(colorLoc, 0.6, 0.6, 0.6, 1.0) // Light gray border
		e.drawRectOutline(buttonX, buttonY, buttonWidth, buttonHeight)

		// Draw button icon/text representation
		gl.Uniform4f(colorLoc, 1.0, 1.0, 1.0, 1.0) // White
		iconX := buttonX + buttonWidth/2 - 8
		iconY := buttonY + buttonHeight/2 - 4

		// Draw different icons for different tools
		switch btn.name {
		case "Select":
			e.drawRect(iconX, iconY, 16, 2) // Cursor icon
		case "Text":
			// Draw "T" shape
			e.drawRect(iconX, iconY, 12, 2)   // Top horizontal line
			e.drawRect(iconX+5, iconY, 2, 10) // Vertical line
		case "Rect":
			e.drawRectOutline(iconX, iconY, 16, 8) // Rectangle outline
		case "Circle":
			e.drawCircleOutline(iconX+8, iconY+4, 6) // Circle outline
		case "Arrow":
			e.drawLine(iconX, iconY+4, iconX+16, iconY+4) // Arrow line
		case "Add Image":
			e.drawRect(iconX, iconY, 16, 8) // Image placeholder
			e.drawRect(iconX+2, iconY+2, 4, 4)
		}
	}
}

// Handle toolbar button clicks
func (e *EditorWindow) handleToolbarClick(x int) {
	const (
		buttonWidth  = 80
		buttonMargin = 5
	)

	// Calculate which button was clicked
	buttonIndex := (x - buttonMargin) / (buttonWidth + buttonMargin)

	switch buttonIndex {
	case 0: // Select tool
		e.currentTool = AnnotationNone
	case 1: // Text tool
		e.currentTool = AnnotationText
	case 2: // Rectangle tool
		e.currentTool = AnnotationRect
	case 3: // Circle tool
		e.currentTool = AnnotationCircle
	case 4: // Arrow tool
		e.currentTool = AnnotationArrow
	case 5: // Add Image button
		e.window.SetUserPointer(unsafe.Pointer(&struct{ takeNewScreenshot bool }{true}))
	}
}

// Draw annotation
func (e *EditorWindow) drawAnnotation(annotation Annotation) {
	gl.UseProgram(e.program)
	useTextureLoc := gl.GetUniformLocation(e.program, gl.Str("useTexture\x00"))
	gl.Uniform1i(useTextureLoc, 0)
	colorLoc := gl.GetUniformLocation(e.program, gl.Str("color\x00"))
	gl.Uniform4f(colorLoc, annotation.Color[0], annotation.Color[1], annotation.Color[2], annotation.Color[3])

	switch annotation.Type {
	case AnnotationText:
		e.drawAnnotationText(annotation)
	case AnnotationRect:
		e.drawAnnotationRect(annotation.Start, annotation.End)
	case AnnotationCircle:
		e.drawAnnotationCircle(annotation.Start, annotation.End)
	case AnnotationArrow:
		e.drawAnnotationArrow(annotation.Start, annotation.End)
	}
}

// Draw rectangle annotation
func (e *EditorWindow) drawAnnotationRect(start, end image.Point) {
	screenStart := e.canvasToScreen(start)
	screenEnd := e.canvasToScreen(end)

	minX, maxX := screenStart.X, screenEnd.X
	minY, maxY := screenStart.Y, screenEnd.Y
	if minX > maxX {
		minX, maxX = maxX, minX
	}
	if minY > maxY {
		minY, maxY = maxY, minY
	}

	e.drawRectOutline(minX, minY, maxX-minX, maxY-minY)
}

// Draw circle annotation
func (e *EditorWindow) drawAnnotationCircle(start, end image.Point) {
	screenStart := e.canvasToScreen(start)
	screenEnd := e.canvasToScreen(end)

	radius := int(float32((screenEnd.X-screenStart.X)*(screenEnd.X-screenStart.X)+(screenEnd.Y-screenStart.Y)*(screenEnd.Y-screenStart.Y)) * 0.5)
	e.drawCircleOutline(screenStart.X, screenStart.Y, radius)
}

// Draw text annotation
func (e *EditorWindow) drawAnnotationText(annotation Annotation) {
	screenPos := e.canvasToScreen(annotation.Start)
	text := annotation.Text
	
	// Only show current typing buffer for the annotation being edited
	if e.textInput && e.drawingAnnotation && annotation.Type == e.currentAnnotation.Type && 
	   annotation.Start.X == e.currentAnnotation.Start.X && annotation.Start.Y == e.currentAnnotation.Start.Y {
		text = e.textBuffer
	}
	
	if len(text) > 0 {
		e.renderText(text, screenPos.X, screenPos.Y+15) // Position text further below cursor
	}
	
	// Only show cursor for current text being edited
	if e.textInput && e.drawingAnnotation && annotation.Type == e.currentAnnotation.Type && 
	   annotation.Start.X == e.currentAnnotation.Start.X && annotation.Start.Y == e.currentAnnotation.Start.Y {
		cursorX := screenPos.X + e.getTextWidth(text)
		e.drawRect(cursorX, screenPos.Y+15, 2, 12) // Position cursor with text
	}
}

// Text rendering system - can be replaced with proper font libraries later
func (e *EditorWindow) renderText(text string, x, y int) {
	if e.fontFace == nil {
		e.loadDefaultFont()
	}

	textImg := e.createTextImage(text)
	textTexture := e.createTextureFromImage(textImg)
	defer gl.DeleteTextures(1, &textTexture)
	e.renderTextTexture(textTexture, x, y, textImg.Bounds().Dx(), textImg.Bounds().Dy())
}

func (e *EditorWindow) loadDefaultFont() {
	e.fontFace = basicfont.Face7x13
}

func (e *EditorWindow) createTextImage(text string) *image.RGBA {
	// Calculate text dimensions
	bounds, _ := font.BoundString(e.fontFace, text)
	textWidth := int((bounds.Max.X - bounds.Min.X) >> 6)
	textHeight := 13 // Fixed height for consistent positioning
	if textWidth == 0 {
		textWidth = len(text) * 7
	}

	// Create image
	img := image.NewRGBA(image.Rect(0, 0, textWidth, textHeight))

	// Create font drawer
	d := &font.Drawer{
		Dst:  img,
		Src:  image.White,
		Face: e.fontFace,
		Dot:  fixed.Point26_6{X: 0, Y: fixed.I(textHeight)}, // Position at bottom of image
	}

	// Draw text
	d.DrawString(text)

	return img
}

func (e *EditorWindow) createTextureFromImage(img *image.RGBA) uint32 {
	var texture uint32
	gl.GenTextures(1, &texture)
	gl.BindTexture(gl.TEXTURE_2D, texture)
	gl.TexParameteri(gl.TEXTURE_2D, gl.TEXTURE_MIN_FILTER, gl.LINEAR)
	gl.TexParameteri(gl.TEXTURE_2D, gl.TEXTURE_MAG_FILTER, gl.LINEAR)
	gl.TexImage2D(gl.TEXTURE_2D, 0, gl.RGBA, int32(img.Bounds().Dx()), int32(img.Bounds().Dy()), 0, gl.RGBA, gl.UNSIGNED_BYTE, gl.Ptr(img.Pix))
	return texture
}

func (e *EditorWindow) renderTextTexture(texture uint32, x, y, width, height int) {
	gl.UseProgram(e.program)
	useTextureLoc := gl.GetUniformLocation(e.program, gl.Str("useTexture\x00"))
	gl.Uniform1i(useTextureLoc, 1)

	w, h := e.window.GetSize()
	x1 := float32(x)/float32(w)*2.0 - 1.0
	y1 := 1.0 - float32(y)/float32(h)*2.0
	x2 := float32(x+width)/float32(w)*2.0 - 1.0
	y2 := 1.0 - float32(y+height)/float32(h)*2.0

	vertices := []float32{
		x1, y1, 0.0, 0.0,
		x2, y1, 1.0, 0.0,
		x2, y2, 1.0, 1.0,
		x1, y1, 0.0, 0.0,
		x2, y2, 1.0, 1.0,
		x1, y2, 0.0, 1.0,
	}

	var vao, vbo uint32
	gl.GenVertexArrays(1, &vao)
	gl.BindVertexArray(vao)
	gl.GenBuffers(1, &vbo)
	gl.BindBuffer(gl.ARRAY_BUFFER, vbo)
	gl.BufferData(gl.ARRAY_BUFFER, len(vertices)*4, gl.Ptr(vertices), gl.STATIC_DRAW)

	vertAttrib := uint32(gl.GetAttribLocation(e.program, gl.Str("vert\x00")))
	texCoordAttrib := uint32(gl.GetAttribLocation(e.program, gl.Str("texCoord\x00")))

	gl.EnableVertexAttribArray(vertAttrib)
	gl.VertexAttribPointer(vertAttrib, 2, gl.FLOAT, false, 16, gl.PtrOffset(0))
	gl.EnableVertexAttribArray(texCoordAttrib)
	gl.VertexAttribPointer(texCoordAttrib, 2, gl.FLOAT, false, 16, gl.PtrOffset(8))

	gl.BindTexture(gl.TEXTURE_2D, texture)
	gl.DrawArrays(gl.TRIANGLES, 0, 6)

	gl.DeleteBuffers(1, &vbo)
	gl.DeleteVertexArrays(1, &vao)
}

func (e *EditorWindow) getTextWidth(text string) int {
	return len(text) * int(e.fontSize/2)
}

// SetFont allows changing the font (for future font selection feature)
func (e *EditorWindow) SetFont(face font.Face) {
	e.fontFace = face
}

// Draw arrow annotation
func (e *EditorWindow) drawAnnotationArrow(start, end image.Point) {
	screenStart := e.canvasToScreen(start)
	screenEnd := e.canvasToScreen(end)

	e.drawLine(screenStart.X, screenStart.Y, screenEnd.X, screenEnd.Y)
}

// Convert canvas coordinates to screen coordinates
func (e *EditorWindow) canvasToScreen(canvasPos image.Point) image.Point {
	return image.Point{
		X: int((float32(canvasPos.X + e.canvasOffset.X)) * e.scale),
		Y: int((float32(canvasPos.Y + e.canvasOffset.Y)) * e.scale),
	}
}

// Convert screen coordinates to canvas coordinates
func (e *EditorWindow) screenToCanvas(screenPos image.Point) image.Point {
	return image.Point{
		X: int(float32(screenPos.X)/e.scale) - e.canvasOffset.X,
		Y: int(float32(screenPos.Y)/e.scale) - e.canvasOffset.Y,
	}
}

// Helper functions for drawing shapes
func (e *EditorWindow) drawRect(x, y, width, height int) {
	w, h := e.window.GetSize()
	x1 := float32(x)/float32(w)*2.0 - 1.0
	y1 := 1.0 - float32(y)/float32(h)*2.0
	x2 := float32(x+width)/float32(w)*2.0 - 1.0
	y2 := 1.0 - float32(y+height)/float32(h)*2.0

	vertices := []float32{x1, y1, x2, y1, x2, y2, x1, y1, x2, y2, x1, y2}
	e.drawVertices(vertices, gl.TRIANGLES)
}

func (e *EditorWindow) drawRectOutline(x, y, width, height int) {
	w, h := e.window.GetSize()
	x1 := float32(x)/float32(w)*2.0 - 1.0
	y1 := 1.0 - float32(y)/float32(h)*2.0
	x2 := float32(x+width)/float32(w)*2.0 - 1.0
	y2 := 1.0 - float32(y+height)/float32(h)*2.0

	vertices := []float32{x1, y1, x2, y1, x2, y2, x1, y2}
	e.drawVertices(vertices, gl.LINE_LOOP)
}

func (e *EditorWindow) drawLine(x1, y1, x2, y2 int) {
	w, h := e.window.GetSize()
	nx1 := float32(x1)/float32(w)*2.0 - 1.0
	ny1 := 1.0 - float32(y1)/float32(h)*2.0
	nx2 := float32(x2)/float32(w)*2.0 - 1.0
	ny2 := 1.0 - float32(y2)/float32(h)*2.0

	vertices := []float32{nx1, ny1, nx2, ny2}
	e.drawVertices(vertices, gl.LINES)
}

func (e *EditorWindow) drawCircleOutline(centerX, centerY, radius int) {
	// Simple circle approximation with line segments
	const segments = 32
	vertices := make([]float32, segments*2)
	w, h := e.window.GetSize()

	for i := 0; i < segments; i++ {
		angle := float32(i) * 2.0 * 3.14159 / segments
		x := centerX + int(float32(radius)*float32(cos(float64(angle))))
		y := centerY + int(float32(radius)*float32(sin(float64(angle))))
		vertices[i*2] = float32(x)/float32(w)*2.0 - 1.0
		vertices[i*2+1] = 1.0 - float32(y)/float32(h)*2.0
	}

	e.drawVertices(vertices, gl.LINE_LOOP)
}

func (e *EditorWindow) drawVertices(vertices []float32, mode uint32) {
	var vao, vbo uint32
	gl.GenVertexArrays(1, &vao)
	gl.BindVertexArray(vao)
	gl.GenBuffers(1, &vbo)
	gl.BindBuffer(gl.ARRAY_BUFFER, vbo)
	gl.BufferData(gl.ARRAY_BUFFER, len(vertices)*4, gl.Ptr(vertices), gl.STATIC_DRAW)

	vertAttrib := uint32(gl.GetAttribLocation(e.program, gl.Str("vert\x00")))
	gl.EnableVertexAttribArray(vertAttrib)
	gl.VertexAttribPointer(vertAttrib, 2, gl.FLOAT, false, 0, nil)

	gl.DrawArrays(mode, 0, int32(len(vertices)/2))

	gl.DeleteBuffers(1, &vbo)
	gl.DeleteVertexArrays(1, &vao)
}

func (e *EditorWindow) drawButton(x, y, width, height int) {
	gl.UseProgram(e.program)

	// Set shader to use color mode
	useTextureLoc := gl.GetUniformLocation(e.program, gl.Str("useTexture\x00"))
	gl.Uniform1i(useTextureLoc, 0)

	// Convert to normalized device coordinates
	windowWidth, windowHeight := e.window.GetSize()
	x1 := float32(x)/float32(windowWidth)*2.0 - 1.0
	y1 := 1.0 - float32(y)/float32(windowHeight)*2.0
	x2 := float32(x+width)/float32(windowWidth)*2.0 - 1.0
	y2 := 1.0 - float32(y+height)/float32(windowHeight)*2.0

	vertices := []float32{
		x1, y1,
		x2, y1,
		x2, y2,
		x1, y1,
		x2, y2,
		x1, y2,
	}

	var vao, vbo uint32
	gl.GenVertexArrays(1, &vao)
	gl.BindVertexArray(vao)
	gl.GenBuffers(1, &vbo)
	gl.BindBuffer(gl.ARRAY_BUFFER, vbo)
	gl.BufferData(gl.ARRAY_BUFFER, len(vertices)*4, gl.Ptr(vertices), gl.STATIC_DRAW)

	vertAttrib := uint32(gl.GetAttribLocation(e.program, gl.Str("vert\x00")))
	gl.EnableVertexAttribArray(vertAttrib)
	gl.VertexAttribPointer(vertAttrib, 2, gl.FLOAT, false, 0, nil)

	gl.DrawArrays(gl.TRIANGLES, 0, 6)

	gl.DeleteBuffers(1, &vbo)
	gl.DeleteVertexArrays(1, &vao)
}

func setupEditorShaders() (uint32, error) {
	vertexShader, err := createShader(`
		#version 410
		in vec2 vert;
		in vec2 texCoord;
		out vec2 fragTexCoord;
		void main() {
			fragTexCoord = texCoord;
			gl_Position = vec4(vert, 0.0, 1.0);
		}
	`+"\x00", gl.VERTEX_SHADER)
	if err != nil {
		return 0, err
	}

	fragmentShader, err := createShader(`
		#version 410
		uniform sampler2D tex;
		uniform vec4 color;
		uniform int useTexture;
		in vec2 fragTexCoord;
		out vec4 outputColor;
		void main() {
			if (useTexture == 1) {
				outputColor = texture(tex, fragTexCoord);
			} else {
				outputColor = color;
			}
		}
	`+"\x00", gl.FRAGMENT_SHADER)
	if err != nil {
		return 0, err
	}

	program := gl.CreateProgram()
	gl.AttachShader(program, vertexShader)
	gl.AttachShader(program, fragmentShader)
	gl.LinkProgram(program)

	gl.DeleteShader(vertexShader)
	gl.DeleteShader(fragmentShader)

	return program, nil
}
