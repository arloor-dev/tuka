import AppKit
let app=NSApplication.shared
app.setActivationPolicy(.accessory)
let w=NSWindow(contentRect:NSRect(x:40,y:60,width:300,height:100),styleMask:[.titled,.closable],backing:.buffered,defer:false)
w.title="TukaAsyncNativeMarker"
w.contentView=NSTextField(labelWithString:"TukaAsyncNativeMarker")
w.orderFrontRegardless()
try String(w.windowNumber).write(toFile:CommandLine.arguments[1],atomically:true,encoding:.utf8)
DispatchQueue.main.asyncAfter(deadline:.now()+180){app.terminate(nil)}
app.run()
