// JXA runs only for an explicit paste. Each item may advertise several formats.
ObjC.import('AppKit')
function run(args) {
    const items = $.NSPasteboard.generalPasteboard.pasteboardItems
    const files = []
    let remaining = 16 * 1024 * 1024
    if (items.count > 16) throw Error('一次最多粘贴 16 张图片')
    for (let i = 0; i < items.count; ++i) {
        const item = items.objectAtIndex(i)
        const url = item.stringForType('public.file-url')
        if (url.js) {
            const file = $.NSURL.URLWithString(url)
            if (!file.isFileURL) throw Error('仅支持本地文件')
            files.push(file.path.js)
            continue
        }
        let data
        for (const type of ['public.png','public.jpeg','org.webmproject.webp','com.compuserve.gif','public.tiff']) {
            const value = item.dataForType(type)
            if (!value.length) continue
            data = value
            if (type === 'public.tiff') {
                const bitmap = $.NSBitmapImageRep.imageRepWithData(value)
                data = bitmap.representationUsingTypeProperties($.NSBitmapImageFileTypePNG, $({}))
            }
            break
        }
        if (!data || !data.length) {
            if (Number(items.count) === 1) return JSON.stringify({text:item.stringForType('public.utf8-plain-text').js || ''})
            throw Error('剪贴板中包含非图片内容')
        }
        const path = args[0] + '/' + i
        remaining -= Number(data.length)
        if (remaining < 0) throw Error('图片总大小超过 16 MiB')
        if (!data.writeToFileAtomically(path, true)) throw Error('无法保存剪贴板图片')
        files.push(path)
    }
    return JSON.stringify({files})
}
