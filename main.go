package main

import (
	"fmt"
	"image"
	"runtime"
	"time"

	"github.com/go-gl/gl/v4.1-core/gl"
	"github.com/go-gl/glfw/v3.3/glfw"
	"github.com/kbinani/screenshot"
)

var (
	window       *glfw.Window
	program      uint32
	startPos     image.Point
	endPos       image.Point
	selecting    bool
	activeEditor *EditorWindow
)

func init() {
	runtime.LockOSThread()
}

const vertexShaderSource = `
#version 410
in vec2 position;
void main() {
    gl_Position = vec4(position, 0.0, 1.0);
}
` + "\x00"

const fragmentShaderSource = `
#version 410
uniform vec4 color;
out vec4 fragColor;
void main() {
	fragColor = color;
}
` + "\x00"

func createShader(source string, shaderType uint32) (uint32, error) {
	shader := gl.CreateShader(shaderType)
	csource, free := gl.Strs(source)
	gl.ShaderSource(shader, 1, csource, nil)
	free()
	gl.CompileShader(shader)

	var status int32
	gl.GetShaderiv(shader, gl.COMPILE_STATUS, &status)
	if status == gl.FALSE {
		var logLength int32
		gl.GetShaderiv(shader, gl.INFO_LOG_LENGTH, &logLength)
		log := make([]byte, logLength)
		gl.GetShaderInfoLog(shader, logLength, nil, &log[0])
		return 0, fmt.Errorf("failed to compile shader: %v", string(log))
	}
	return shader, nil
}

func setupShaders() error {
	vertexShader, err := createShader(vertexShaderSource, gl.VERTEX_SHADER)
	if err != nil {
		return err
	}
	defer gl.DeleteShader(vertexShader)

	fragmentShader, err := createShader(fragmentShaderSource, gl.FRAGMENT_SHADER)
	if err != nil {
		return err
	}
	defer gl.DeleteShader(fragmentShader)

	program = gl.CreateProgram()
	gl.AttachShader(program, vertexShader)
	gl.AttachShader(program, fragmentShader)
	gl.LinkProgram(program)

	var status int32
	gl.GetProgramiv(program, gl.LINK_STATUS, &status)
	if status == gl.FALSE {
		var logLength int32
		gl.GetProgramiv(program, gl.INFO_LOG_LENGTH, &logLength)
		log := make([]byte, logLength)
		gl.GetProgramInfoLog(program, logLength, nil, &log[0])
		return fmt.Errorf("failed to link program: %v", string(log))
	}

	return nil
}

func drawOverlay() {
	gl.UseProgram(program)

	// Full screen quad
	vertices := []float32{
		-1.0, -1.0, // bottom left
		1.0, -1.0, // bottom right
		1.0, 1.0, // top right
		-1.0, -1.0, // bottom left
		1.0, 1.0, // top right
		-1.0, 1.0, // top left
	}

	var vao, vbo uint32
	gl.GenVertexArrays(1, &vao)
	gl.BindVertexArray(vao)
	gl.GenBuffers(1, &vbo)
	gl.BindBuffer(gl.ARRAY_BUFFER, vbo)
	gl.BufferData(gl.ARRAY_BUFFER, len(vertices)*4, gl.Ptr(vertices), gl.STATIC_DRAW)

	position := uint32(gl.GetAttribLocation(program, gl.Str("position\x00")))
	gl.EnableVertexAttribArray(position)
	gl.VertexAttribPointer(position, 2, gl.FLOAT, false, 0, nil)

	colorLoc := gl.GetUniformLocation(program, gl.Str("color\x00"))
	if !selecting {
		gl.Uniform4f(colorLoc, 0.0, 0.0, 0.0, 0.01) // Almost completely transparent when not selecting
	} else {
		gl.Uniform4f(colorLoc, 0.0, 0.0, 0.0, 0.3) // More visible when selecting
	}

	gl.DrawArrays(gl.TRIANGLES, 0, 6)

	gl.DeleteBuffers(1, &vbo)
	gl.DeleteVertexArrays(1, &vao)
}

func drawSelectionRect() {
	if !selecting {
		return
	}

	gl.UseProgram(program)

	// Convert screen coordinates to normalized device coordinates (-1 to 1)
	width, height := window.GetSize()
	menuBarHeight := 25 // Same as in main()

	// Adjust coordinates to be relative to window (subtract menu bar height)
	x1 := (float32(startPos.X)/float32(width))*2.0 - 1.0
	y1 := -(float32(startPos.Y-menuBarHeight)/float32(height))*2.0 + 1.0
	x2 := (float32(endPos.X)/float32(width))*2.0 - 1.0
	y2 := -(float32(endPos.Y-menuBarHeight)/float32(height))*2.0 + 1.0

	vertices := []float32{
		x1, y1,
		x2, y1,
		x2, y2,
		x1, y2,
	}

	var vao, vbo uint32
	gl.GenVertexArrays(1, &vao)
	gl.BindVertexArray(vao)
	gl.GenBuffers(1, &vbo)
	gl.BindBuffer(gl.ARRAY_BUFFER, vbo)
	gl.BufferData(gl.ARRAY_BUFFER, len(vertices)*4, gl.Ptr(vertices), gl.STATIC_DRAW)

	position := uint32(gl.GetAttribLocation(program, gl.Str("position\x00")))
	gl.EnableVertexAttribArray(position)
	gl.VertexAttribPointer(position, 2, gl.FLOAT, false, 0, nil)

	colorLoc := gl.GetUniformLocation(program, gl.Str("color\x00"))
	gl.Uniform4f(colorLoc, 0.0, 0.5, 1.0, 1.0) // Blue selection rectangle

	gl.DrawArrays(gl.LINE_LOOP, 0, 4)

	gl.DeleteBuffers(1, &vbo)
	gl.DeleteVertexArrays(1, &vao)
}

func captureScreenshot() {
	// Hide window first
	window.Hide()
	// Longer delay to ensure screen updates
	time.Sleep(500 * time.Millisecond)

	// Normalize coordinates
	if startPos.X > endPos.X {
		startPos.X, endPos.X = endPos.X, startPos.X
	}
	if startPos.Y > endPos.Y {
		startPos.Y, endPos.Y = endPos.Y, startPos.Y
	}

	width := endPos.X - startPos.X
	height := endPos.Y - startPos.Y

	if width <= 0 || height <= 0 {
		return
	}

	// Use direct capture with absolute screen coordinates
	img, err := screenshot.CaptureRect(image.Rect(startPos.X, startPos.Y, endPos.X, endPos.Y))
	if err != nil {
		fmt.Printf("Failed to capture screenshot: %v\n", err)
		return
	}

	if img == nil {
		fmt.Println("Failed to capture screenshot")
		return
	}

	// Create and show editor window with the captured screenshot
	if activeEditor == nil {
		editor, err := NewEditorWindow()
		if err != nil {
			fmt.Printf("Failed to create editor window: %v\n", err)
			return
		}
		activeEditor = editor
	}

	activeEditor.AddImage(img)
}

func createScreenshotWindow(mode *glfw.VidMode) error {
	glfw.WindowHint(glfw.Decorated, glfw.False)
	glfw.WindowHint(glfw.TransparentFramebuffer, glfw.True)
	glfw.WindowHint(glfw.Floating, glfw.True)
	glfw.WindowHint(glfw.AlphaBits, 8)
	glfw.WindowHint(glfw.ContextVersionMajor, 4)
	glfw.WindowHint(glfw.ContextVersionMinor, 1)
	glfw.WindowHint(glfw.OpenGLProfile, glfw.OpenGLCoreProfile)
	glfw.WindowHint(glfw.OpenGLForwardCompatible, glfw.True)

	var err error
	window, err = glfw.CreateWindow(mode.Width, mode.Height, "Screenshot", nil, nil)
	if err != nil {
		return fmt.Errorf("failed to create window: %v", err)
	}

	window.SetPos(0, 0)
	window.MakeContextCurrent()

	if err := gl.Init(); err != nil {
		return err
	}

	if err := setupShaders(); err != nil {
		return err
	}

	gl.Enable(gl.BLEND)
	gl.BlendFunc(gl.SRC_ALPHA, gl.ONE_MINUS_SRC_ALPHA)

	window.SetInputMode(glfw.CursorMode, glfw.CursorNormal)

	// Approximate height of macOS menu bar
	menuBarHeight := 25

	window.SetMouseButtonCallback(func(w *glfw.Window, button glfw.MouseButton, action glfw.Action, mods glfw.ModifierKey) {
		if button == glfw.MouseButton1 {
			x, y := w.GetCursorPos()
			pos := image.Point{X: int(x), Y: int(y) + menuBarHeight}

			if action == glfw.Press {
				selecting = true
				startPos = pos
				endPos = pos
			} else if action == glfw.Release && selecting {
				selecting = false
				endPos = pos
				captureScreenshot()
				w.SetShouldClose(true)
			}
		}
	})

	window.SetCursorPosCallback(func(w *glfw.Window, x, y float64) {
		if selecting {
			endPos = image.Point{X: int(x), Y: int(y) + menuBarHeight}
		}
	})

	return nil
}

func startScreenshot() {
	// Reset screenshot coordinates
	startPos = image.Point{}
	endPos = image.Point{}
	selecting = false

	primary := glfw.GetPrimaryMonitor()
	mode := primary.GetVideoMode()

	if err := createScreenshotWindow(mode); err != nil {
		panic(err)
	}

	for !window.ShouldClose() {
		gl.ClearColor(0.0, 0.0, 0.0, 0.0)
		gl.Clear(gl.COLOR_BUFFER_BIT)

		drawOverlay()
		drawSelectionRect()

		window.SwapBuffers()
		glfw.WaitEvents()
	}
}

func main() {
	if err := glfw.Init(); err != nil {
		panic(fmt.Errorf("failed to initialize glfw: %v", err))
	}
	defer glfw.Terminate()

	// Take initial screenshot
	startScreenshot()
	if window != nil {
		window.Destroy()
		window = nil
	}

	// Break if no screenshot was taken and no editor exists
	if activeEditor == nil {
		return
	}

	// Set the editor window context current
	activeEditor.window.MakeContextCurrent()
	// Small delay to ensure window is fully initialized
	time.Sleep(50 * time.Millisecond)
	width, height := activeEditor.window.GetFramebufferSize()
	gl.Viewport(0, 0, int32(width), int32(height))

	// Run the editor window
	for !activeEditor.window.ShouldClose() {
		// Ensure viewport is correct each frame
		width, height := activeEditor.window.GetFramebufferSize()
		gl.Viewport(0, 0, int32(width), int32(height))

		gl.Clear(gl.COLOR_BUFFER_BIT)
		gl.ClearColor(0.2, 0.2, 0.2, 1.0)

		// Draw the editor content
		activeEditor.Run()

		// Check if user wants to take new screenshot
		if ptr := activeEditor.window.GetUserPointer(); ptr != nil {
			activeEditor.window.SetUserPointer(nil)
			// Hide editor window before taking screenshot
			activeEditor.window.Hide()
			// Take new screenshot and return to editor
			startScreenshot()
			if window != nil {
				window.Destroy()
				window = nil
			}
			// Show editor window again and reset OpenGL context
			activeEditor.window.Show()
			activeEditor.window.MakeContextCurrent()
			width, height := activeEditor.window.GetFramebufferSize()
			gl.Viewport(0, 0, int32(width), int32(height))
		}

		// Process events
		glfw.PollEvents()
	}

	// Editor window closed, exit main loop

	// Clean up at the end
	if activeEditor != nil {
		activeEditor.window.Destroy()
		activeEditor = nil
	}
}
