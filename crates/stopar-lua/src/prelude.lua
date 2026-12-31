-- What scripts from tables find in Lua here. It runs before anything else, in the same sandbox, so it is no
-- protection: whatever a script asks for goes through `native`, and Stopar checks it there.
local native = ...

local error, type, tostring, tonumber, select, pairs, ipairs, pcall, next =
  error, type, tostring, tonumber, select, pairs, ipairs, pcall, next
local setmetatable, rawget, rawset, rawequal = setmetatable, rawget, rawset, rawequal
local floor, tointeger, mathtype = math.floor, math.tointeger, math.type
local pack, unpack, concat, insert, remove, sort = table.pack, table.unpack, table.concat, table.insert, table.remove, table.sort
local spack, sunpack, lower, char, byte = string.pack, string.unpack, string.lower, string.char, string.byte
local uchar, codes, format, rep, sub = utf8.char, utf8.codes, string.format, string.rep, string.sub
local G = _G

-- Errors are texts with a place, as those of Lua itself.
local function fail(text) error(native.where() .. text, 0) end

-- Lua calls `__gc` whenever it likes and without any limit of time, so there is none.
do
  local raw = setmetatable
  function G.setmetatable(object, meta)
    if type(meta) == "table" and rawget(meta, "__gc") ~= nil then fail("__gc does not work here") end
    local ok, result = pcall(raw, object, meta)
    if not ok then fail((result:gsub("^%[Stopar%]:%d+: ", ""))) end
    return result
  end
end

-- Only text can be loaded: bytecode could break Lua itself.
do
  local raw = load
  function load(chunk, name, _, ...) return raw(chunk, name, "t", ...) end
  function loadstring(text, name) return raw(text, name or text, "t") end
  dofile, loadfile = nil, nil
  string.dump = nil
  os = setmetatable({ clock = os.clock, time = os.time, date = os.date }, {
    __index = function(_, name) fail("os." .. tostring(name) .. ": scripts have no access to the system") end,
    __metatable = false,
  })
  G.unpack = unpack
  math.pow = math.pow or function(x, y) return x ^ y end
  math.log10 = math.log10 or function(x) return math.log(x, 10) end
end

-- The answer of Stopar. A refusal is an error; `nil, reason` means that an address leads nowhere.
local function ask(name, ...)
  local ok, value, reason = native[name](...)
  if not ok then fail(value) end
  return value, reason
end

local function whole(value, what)
  local number = tonumber(value)
  local result = number and (tointeger(number) or mathtype(number) == "float" and number == number
    and number > -2 ^ 63 and number < 2 ^ 63 and tointeger(number < 0 and -floor(-number) or floor(number)))
  if not result then fail((what or "the value") .. " has to be a number, not " .. (value == nil and "nil" or tostring(value))) end
  return result
end

local function text(value, what)
  local kind = type(value)
  if kind ~= "string" and kind ~= "number" then fail((what or "the value") .. " has to be a text, not " .. kind) end
  return tostring(value)
end

---------------------------------------------------------------------------------------------------- addresses

local lookup_errors = true

function errorOnLookupFailure(state)
  local before = lookup_errors
  lookup_errors = state and true or false
  return before
end

-- An address for `native`: a whole number or a text.
local function at(value)
  if type(value) == "string" then return value end
  return whole(value, "the address")
end

local function found(value, reason, otherwise)
  if value ~= nil then return value end
  if reason and lookup_errors then fail(reason) end
  return otherwise
end

function getAddress(value)
  if type(value) == "number" then return whole(value) end
  local addr, reason = ask("resolve", text(value, "the address"))
  return found(addr, reason, 0)
end
GetAddress = getAddress

function getAddressSafe(value)
  if type(value) == "number" then return whole(value) end
  if type(value) ~= "string" then return nil end
  return (ask("resolve", value))
end

function getNameFromAddress(addr) return (ask("name_of", getAddress(addr))) end
function inModule(addr) return not not ask("name_of", getAddress(addr)):find("+", 1, true) end
function getModuleSize(name) return (ask("module_size", text(name, "the name"))) end
function registerSymbol(name, addr) ask("add_symbol", text(name, "the name"), at(addr)) end
function unregisterSymbol(name) ask("remove_symbol", text(name, "the name")) end
function reinitializeSymbolhandler() end
waitForExports, waitForSections, waitforsymbols, waitForPDB =
  reinitializeSymbolhandler, reinitializeSymbolhandler, reinitializeSymbolhandler, reinitializeSymbolhandler

------------------------------------------------------------------------------------------------------- memory

local function read(addr, size) return found(ask("read", at(addr), size)) end

local function reader(size, plain, signed)
  return function(addr, is_signed)
    local bytes = read(addr, size)
    return bytes and (sunpack(is_signed and signed or plain, bytes))
  end
end

readByte = reader(1, "<I1", "<i1")
readShortInteger = readByte
readSmallInteger = reader(2, "<I2", "<i2")
readInteger = reader(4, "<I4", "<i4")
readQword = reader(8, "<i8", "<i8")
readFloat = reader(4, "<f", "<f")
readDouble = reader(8, "<d", "<d")
function readPointer(addr) return (targetIs64Bit() and readQword or readInteger)(addr) end

function readBytes(addr, count, as_table)
  count = count == nil and 1 or whole(count, "the count")
  if count < 1 then return as_table and {} or nil end
  local bytes = read(addr, count)
  if not bytes then return nil end
  if as_table then
    local all = {}
    for first = 1, count, 4096 do
      local part = { byte(bytes, first, first + 4095) }
      for i = 1, #part do all[first + i - 1] = part[i] end
    end
    return all
  end
  if count > 4096 then fail("more than 4096 bytes have to be read as a table: readBytes(address, count, true)") end
  return byte(bytes, 1, -1)
end

local function from_wide(bytes)
  local out, high = {}, nil
  for i = 1, #bytes - 1, 2 do
    local unit = sunpack("<I2", bytes, i)
    if high and unit >= 0xDC00 and unit < 0xE000 then
      out[#out + 1], high = uchar(0x10000 + ((high - 0xD800) << 10) + unit - 0xDC00), nil
    elseif unit >= 0xD800 and unit < 0xDC00 then
      high = unit
    else
      out[#out + 1], high = uchar(unit >= 0xDC00 and unit < 0xE000 and 0xFFFD or unit), nil
    end
  end
  return concat(out)
end

local function to_wide(value)
  if not utf8.len(value) then value = value:gsub("[\128-\255]", function(c) return uchar(byte(c)) end) end
  local out = {}
  for _, code in codes(value) do
    out[#out + 1] = code < 0x10000 and spack("<I2", code)
      or spack("<I2I2", 0xD800 + (code - 0x10000 >> 10), 0xDC00 + (code - 0x10000 & 0x3FF))
  end
  return concat(out)
end

function readString(addr, most, wide)
  most = most == nil and 255 or whole(most, "the length")
  if most < 1 then return "" end
  local bytes = found(ask("read_text", at(addr), most, wide and true or false))
  return bytes and (wide and from_wide(bytes) or bytes)
end

local function write(addr, bytes) return found(ask("write", at(addr), bytes), nil, false) end

local function writer(size)
  return function(addr, value) return write(addr, sub(spack("<i8", whole(value)), 1, size)) end
end

writeByte = writer(1)
writeShortInteger = writeByte
writeSmallInteger = writer(2)
writeInteger = writer(4)
writeQword = writer(8)
function writePointer(addr, value) return (targetIs64Bit() and writeQword or writeInteger)(addr, value) end

local function number(value) return tonumber(value) or whole(value) end
function writeFloat(addr, value) return write(addr, spack("<f", number(value))) end
function writeDouble(addr, value) return write(addr, spack("<d", number(value))) end
function writeString(addr, value, wide)
  value = text(value, "the text")
  return write(addr, wide and to_wide(value) or value)
end

local function bytes_of(all)
  local out = {}
  for i = 1, #all do out[i] = char(whole(all[i], "a byte") & 0xFF) end
  return concat(out)
end

function writeBytes(addr, first, ...) return write(addr, bytes_of(type(first) == "table" and first or { first, ... })) end

-------------------------------------------------------------------------------------- numbers and tables of bytes

local function to_table(bytes) return { byte(bytes, 1, -1) } end
local function integer_table(size)
  return function(value) return to_table(sub(spack("<i8", whole(value)), 1, size)) end
end
wordToByteTable, dwordToByteTable, qwordToByteTable = integer_table(2), integer_table(4), integer_table(8)
function floatToByteTable(value) return to_table(spack("<f", number(value))) end
function doubleToByteTable(value) return to_table(spack("<d", number(value))) end
function stringToByteTable(value) return to_table(text(value)) end
function wideStringToByteTable(value) return to_table(to_wide(text(value))) end

local function part(all, first, size)
  if type(all) ~= "table" then fail("a table of bytes is needed, not " .. type(all)) end
  first = first or 1
  local out = {}
  for i = 1, size or #all - first + 1 do out[i] = all[first + i - 1] or 0 end
  return bytes_of(out)
end
function byteTableToWord(all, signed, first) return (sunpack(signed and "<i2" or "<I2", part(all, first, 2))) end
function byteTableToDword(all, signed, first) return (sunpack(signed and "<i4" or "<I4", part(all, first, 4))) end
function byteTableToQword(all, first) return (sunpack("<i8", part(all, first, 8))) end
function byteTableToFloat(all, first) return (sunpack("<f", part(all, first, 4))) end
function byteTableToDouble(all, first) return (sunpack("<d", part(all, first, 8))) end
function byteTableToString(all, first) return (part(all, first):match("^[^\0]*")) end
function byteTableToWideString(all, first) return (from_wide(part(all, first)):match("^[^\0]*")) end

function bOr(a, b) return a | b end
function bXor(a, b) return a ~ b end
function bAnd(a, b) return a & b end
function bShl(a, b) return a << b end
function bShr(a, b) return a >> b end
function bNot(a) return ~a end
function signExtend(value, bit)
  local top = 1 << whole(bit, "the bit")
  return ((whole(value) & ((top << 1) - 1)) ~ top) - top
end

------------------------------------------------------------------------------------------------------ objects

-- Objects of Cheat Engine take names in any case, and their methods can be called with a dot as well as a colon.
local store = setmetatable({}, { __mode = "k" })

-- What only changes the look is left out, and the output says so once. Anything else would be missed.
local IGNORED = {}
for key in ("imageindex hint default radioitem groupindex color collapsed options async dontsave showashex showassigned dropdowndescriptiononly displayasdropdownlistitem"):gmatch("%S+") do
  IGNORED[key] = {}
end

local function class(name, define)
  local get, set, methods = {}, {}, {}
  local meta = { __name = name }
  function meta.__index(self, key)
    if type(key) == "number" and get.item then return get.item(self, key) end
    local small = type(key) == "string" and lower(key) or key
    if get[small] then return get[small](self) end
    local method = methods[small]
    if method then
      return function(first, ...)
        if rawequal(first, self) then return method(self, ...) end
        return method(self, first, ...)
      end
    end
    local why = type(key) == "string" and native.missing_member(key)
    if why then fail(key .. ": " .. why) end
    return store[self].extra[key]
  end
  function meta.__newindex(self, key, value)
    if type(key) == "number" and set.item then return set.item(self, key, value) end
    local small = type(key) == "string" and lower(key) or key
    if set[small] then return set[small](self, value) end
    if (get[small] or methods[small]) and not IGNORED[small] then fail(name .. "." .. key .. " cannot be changed") end
    if type(small) == "string" and native.unsupported(small) then
      fail(name .. "." .. key .. ": Stopar does not support it")
    end
    if IGNORED[small] and not IGNORED[small].said then
      IGNORED[small].said = true
      native.print(key .. " is left out, Stopar shows entries its own way")
    end
    store[self].extra[key] = value
  end
  meta.__metatable = false
  define(get, set, methods, meta)
  return function(data)
    local self = setmetatable({}, meta)
    data.extra = {}
    store[self] = data
    return self
  end
end

-- An event is a function or the name of one that the script defines.
local builtin = {}
local function event(value)
  if value == nil or type(value) == "function" then return value end
  if type(value) ~= "string" then fail("an event needs a function or its name, not " .. type(value)) end
  return function(...)
    local f = rawget(G, value)
    if type(f) ~= "function" or builtin[f] then fail(value .. " is not a function of this script") end
    return f(...)
  end
end

local function indexed(self, item)
  return setmetatable({}, { __index = function(_, i) return item(self, i) end })
end

local new_strings = class("StringList", function(get, set, methods, meta)
  local function changed(self)
    local data = store[self]
    if data.sorted then sort(data) end
  end
  local function check(self, i)
    i = whole(i, "the index")
    if i < 0 or i >= #store[self] then fail("the list has no item " .. i) end
    return i + 1
  end
  function get.item(self, i) return store[self][check(self, i)] end
  function set.item(self, i, value) store[self][check(self, i)] = text(value) end
  function get.count(self) return #store[self] end
  function get.text(self)
    local all = store[self]
    return #all == 0 and "" or concat(all, "\n") .. "\n"
  end
  function set.text(self, value)
    methods.clear(self)
    methods.addtext(self, value)
  end
  function get.commatext(self) return concat(store[self], ",") end
  function get.sorted(self) return store[self].sorted or false end
  function set.sorted(self, value)
    store[self].sorted = value and true or false
    changed(self)
  end
  function get.string(self) return indexed(self, get.item) end
  function methods.add(self, value)
    local data = store[self]
    if #data >= 1000000 then fail("the list is too long") end
    value = text(value)
    data[#data + 1] = value
    changed(self)
    if data.added then data.added(value) end
    return #data - 1
  end
  function methods.addtext(self, value)
    for line in (text(value):gsub("\r\n", "\n")):gmatch("([^\n]*)\n?") do
      if line ~= "" then methods.add(self, line) end
    end
  end
  function methods.insert(self, i, value) insert(store[self], whole(i) + 1, text(value)) end
  function methods.delete(self, i) remove(store[self], check(self, i)) end
  function methods.remove(self, value)
    local i = methods.indexof(self, value)
    if i >= 0 then remove(store[self], i + 1) end
  end
  function methods.indexof(self, value)
    value = lower(text(value))
    for i, item in ipairs(store[self]) do
      if lower(item) == value then return i - 1 end
    end
    return -1
  end
  function methods.clear(self)
    local data = store[self]
    for i = #data, 1, -1 do data[i] = nil end
  end
  function methods.sort(self) sort(store[self]) end
  methods.getcount, methods.gettext, methods.settext = get.count, get.text, set.text
  methods.getstring, methods.setstring = get.item, set.item
  methods.getsorted, methods.setsorted = get.sorted, set.sorted
  function methods.destroy() end
  methods.free = methods.destroy
  function meta.__len(self) return #store[self] end
end)

function createStringlist() return new_strings {} end
createStringList = createStringlist

------------------------------------------------------------------------------------------------------ searching

local function hex_list(all)
  if #all == 0 then return nil end
  local list = new_strings {}
  local data = store[list]
  for i = 1, #all do data[i] = format("%08X", all[i]) end
  return list
end

local function pattern_of(first, ...)
  if type(first) == "string" then return first, ... end
  local all = { first, ... }
  if type(first) == "table" then all = first end
  for i = 1, #all do
    local value = tointeger(all[i])
    all[i] = value and value >= 0 and value <= 255 and format("%02X", value) or "??"
  end
  return concat(all, " ")
end

local function scan(module, most, pattern, protection, kind, param)
  if kind ~= nil and kind ~= 0 then
    param = type(param) == "number" and format("%X", whole(param)) or text(param, "the alignment")
  else
    kind = nil
  end
  return ask("scan", pattern, module, protection and text(protection, "the protection") or "", kind, param, most)
end

function AOBScan(...) return hex_list(scan(nil, 10000, pattern_of(...))) end
function AOBScanUnique(...) return scan(nil, 2, pattern_of(...))[1] end
function AOBScanModuleUnique(module, ...) return scan(text(module, "the module"), 2, pattern_of(...))[1] end

------------------------------------------------------------------------------------------------------ processes

function getOpenedProcessID() return native.pid() end
function targetIs64Bit() return native.wide() end
function targetIsX86() return true end
function targetIsArm() return false end
targetIsAndroid, targetIsRosetta = targetIsArm, targetIsArm
function cheatEngineIs64Bit() return true end
function getPointerSize() return targetIs64Bit() and 8 or 4 end
function getOperatingSystem() return 0 end

function getProcesslist(strings)
  local all = ask("games")
  if strings == nil then return all end
  local ids = {}
  for pid in pairs(all) do ids[#ids + 1] = pid end
  sort(ids)
  for _, pid in ipairs(ids) do strings.add(format("%08X-%s", pid, all[pid])) end
end

function getProcessIDFromProcessName(name)
  name = lower(text(name, "the name"))
  for pid, found_name in pairs(ask("games")) do
    if lower(found_name) == name then return pid end
  end
  return nil
end

function openProcess(program)
  if type(program) == "number" then ask("open_id", whole(program)) else ask("open_name", text(program, "the program")) end
end
OpenProcess = openProcess

local attach = new_strings { added = function(name) ask("want_game", name) end }
function getAutoAttachList() return attach end

------------------------------------------------------------------------------------------------- the address table

local TYPES = {
  [0] = "vtByte", "vtWord", "vtDword", "vtQword", "vtSingle", "vtDouble", "vtString", "vtUnicodeString", "vtByteArray",
  "vtBinary", "vtAll", "vtAutoAssembler", "vtPointer", "vtCustom", "vtGrouped",
}
for value, name in pairs(TYPES) do G[name] = value end
local AA = vtAutoAssembler

local handlers = {} -- by the number of the entry
local records = setmetatable({}, { __mode = "v" })
local record

local function type_of(value)
  if type(value) == "string" then
    for i, name in pairs(TYPES) do
      if lower(name) == lower(value) then return i end
    end
    fail(value .. " is not a type")
  end
  return whole(value, "the type")
end

-- A whole number stays one in the text, whatever Lua makes of it.
local function shown(value)
  if type(value) == "boolean" then return value and "1" or "0" end
  if mathtype(value) == "float" and tointeger(value) then value = tointeger(value) end
  return text(value)
end

local new_record = class("MemoryRecord", function(get, set, methods, meta)
  local function info(self) return (ask("entry", store[self].key)) end
  local function change(self, what, ...) return ask("set_" .. what, store[self].key, ...) end
  local function kind(name, field)
    return function(self) return info(self).kind[field] end,
      function(self, value)
        local now = info(self).kind
        now[field] = value
        change(self, "type", now.number, now.len, now.start)
      end
  end
  function get.id(self) return info(self).id end
  function get.index(self) return info(self).index end
  function get.description(self) return info(self).description end
  function set.description(self, value) change(self, "description", text(value, "the description")) end
  function get.address(self) return info(self).address end
  function get.addressstring(self)
    local current = info(self).current
    return current and format("%X", current) or "??"
  end
  function get.currentaddress(self) return info(self).current or 0 end
  local function set_address(self, value)
    if type(value) == "number" then value = format("%X", whole(value)) end
    change(self, "address", text(value, "the address"))
  end
  set.address = set_address
  function get.type(self) return info(self).kind.number end
  function set.type(self, value)
    local now = info(self).kind
    change(self, "type", type_of(value), now.len, now.start)
  end
  function get.vartype(self) return TYPES[info(self).kind.number] end
  set.vartype = set.type
  function get.value(self) return info(self).value or "??" end
  function set.value(self, value) change(self, "value", shown(value)) end
  function get.numericalvalue(self)
    local all = info(self)
    return all.value and tonumber(all.value, all.hex and 16 or nil)
  end
  function get.active(self) return info(self).active end
  function set.active(self, on) change(self, "active", on and true or false) end
  function get.script(self) return (ask("script_of", store[self].key)) end
  function set.script(self, value) change(self, "script", text(value, "the script")) end
  function get.showashex(self) return info(self).hex end
  function get.showassigned(self) return info(self).signed end
  function get.isgroupheader(self) return info(self).kind.number == 255 end
  function get.isreadable(self) return info(self).value ~= nil end
  function get.count(self) return info(self).children end
  function get.item(self, i) return record(ask("child", store[self].key, whole(i, "the index"))) end
  function get.child(self) return indexed(self, get.item) end
  function get.parent(self) return record(info(self).parent) end
  function set.parent(self, value) change(self, "parent", value and store[value].key) end
  function get.offsetcount(self) return #info(self).offsets end
  function set.offsetcount(self, count)
    local all = info(self).offsets
    count = whole(count, "the count")
    if count < 0 or count > 64 then fail("a pointer can have at most 64 offsets") end
    while #all > count do remove(all) end
    while #all < count do all[#all + 1] = "0" end
    change(self, "offsets", all)
  end
  local function offset_text(self, i) return info(self).offsets[whole(i, "the index") + 1] end
  local function set_offset(self, i, value)
    local all = info(self).offsets
    i = whole(i, "the index") + 1
    if i < 1 or i > #all then fail("the entry has no offset " .. i - 1) end
    all[i] = type(value) == "number" and (value < 0 and format("-%X", -whole(value)) or format("%X", whole(value))) or text(value)
    change(self, "offsets", all)
  end
  local function offset(self, i)
    local value = offset_text(self, i)
    if not value then return nil end
    local negative, digits = value:match("^%s*(%-?)%+?(%x+)%s*$")
    if not digits then return getAddress(value) end
    return negative == "-" and -tonumber(digits, 16) or tonumber(digits, 16)
  end
  local function offsets(self, item)
    return setmetatable({}, {
      __index = function(_, i) return item(self, i) end,
      __newindex = function(_, i, value) set_offset(self, i, value) end,
    })
  end
  function get.offset(self) return offsets(self, offset) end
  function get.offsettext(self) return offsets(self, offset_text) end
  get["string"] = function(self)
    local get_len, set_len = kind("String", "len")
    return setmetatable({}, {
      __index = function(_, key)
        if lower(key) == "size" then return get_len(self) end
        if lower(key) == "unicode" then return info(self).kind.number == vtUnicodeString end
      end,
      __newindex = function(_, key, value)
        if lower(key) == "size" then return set_len(self, whole(value)) end
        if lower(key) == "unicode" then set.type(self, value and vtUnicodeString or vtString) end
      end,
    })
  end
  function get.aob(self)
    local get_len, set_len = kind("Aob", "len")
    return setmetatable({}, {
      __index = function(_, key) if lower(key) == "size" then return get_len(self) end end,
      __newindex = function(_, key, value) if lower(key) == "size" then set_len(self, whole(value)) end end,
    })
  end

  local function watch(name)
    return function(self) return (handlers[store[self].key] or {})[name] end,
      function(self, value)
        local key = store[self].key
        local mine = handlers[key] or {}
        mine[name], mine.record = event(value), self
        handlers[key] = mine
        ask("watch_entry", key, mine.on ~= nil, mine.off ~= nil)
      end
  end
  get.onactivate, set.onactivate = watch("on")
  get.ondeactivate, set.ondeactivate = watch("off")

  methods.getid, methods.getdescription, methods.setdescription = get.id, get.description, set.description
  methods.getcurrentaddress, methods.getvalue, methods.setvalue = get.currentaddress, get.value, set.value
  methods.getactive, methods.setactive, methods.isactive = get.active, set.active, get.active
  methods.gettype, methods.settype, methods.getscript, methods.setscript = get.type, set.type, get.script, set.script
  methods.getoffsetcount, methods.setoffsetcount, methods.getoffset, methods.setoffset =
    get.offsetcount, set.offsetcount, offset, set_offset
  methods.getcount, methods.getchild = get.count, get.item
  function methods.getaddress(self)
    local all = info(self)
    if #all.offsets == 0 then return all.address end
    local out = {}
    for i = 1, #all.offsets do out[i] = offset(self, i - 1) end
    return all.address, out
  end
  function methods.setaddress(self, value, list)
    set_address(self, value)
    if type(list) == "table" then
      local all = {}
      for i, one in ipairs(list) do all[i] = type(one) == "number" and format("%X", whole(one)) or text(one) end
      change(self, "offsets", all)
    elseif list == nil and #info(self).offsets > 0 then
      change(self, "offsets", {})
    end
  end
  function methods.appendtoentry(self, other) set.parent(self, other) end
  function methods.reinterpret() end
  function methods.beginedit() end
  function methods.endedit() end
  function methods.destroy(self) ask("remove_entry", store[self].key) end
  methods.delete = methods.destroy
end)

function record(key)
  if key == nil then return nil end
  local known = records[key]
  if not known then
    known = new_record { key = key }
    records[key] = known
  end
  return known
end

local list = class("Addresslist", function(get, _, methods)
  function get.count() return (ask("count")) end
  function get.item(_, i) return record(ask("entry_at", whole(i, "the index"))) end
  function get.memoryrecord(self) return indexed(self, get.item) end
  methods.getcount, methods.getmemoryrecord = get.count, get.item
  function methods.getmemoryrecordbydescription(_, name) return record(ask("entry_by_name", text(name, "the description"))) end
  function methods.getmemoryrecordbyid(_, id) return record(ask("entry_by_id", whole(id, "the ID"))) end
  function methods.creatememoryrecord() return record(ask("add_entry")) end
  function methods.rebuilddescriptioncache() end
end) {}
AddressList = list
function getAddressList() return list end

------------------------------------------------------------------------------------------------- Auto Assembler

local undo = {}

function autoAssemble(script, own, info)
  if type(own) == "table" then own, info = nil, own end
  if own then fail("autoAssemble: scripts have no access to the memory of Stopar") end
  script = text(script, "the script")
  local id = info and undo[info]
  if info and not id then fail("autoAssemble: this was not returned by autoAssemble") end
  local result, reason
  if id then result, reason = ask("take_back", id, script) else result, reason = ask("assemble", script) end
  if not result then return false, reason end
  if id then
    undo[info] = nil
    return true
  end
  local new = {}
  undo[new] = result
  return true, new
end

function autoAssembleCheck(script, enable)
  local result, reason = ask("check_assembly", text(script, "the script"), enable ~= false)
  if result then return true end
  return false, reason
end

local commands = {}
function registerAutoAssemblerCommand(name, f)
  name = lower(text(name, "the name"))
  f = event(f)
  if not f then fail("registerAutoAssemblerCommand needs a function") end
  ask("add_command", name)
  commands[name] = f
end
function unregisterAutoAssemblerCommand(name)
  name = lower(text(name, "the name"))
  commands[name] = nil
  ask("remove_command", name)
end

local speed = 1
function speedhack_setSpeed(value)
  value = number(value)
  ask("set_speed", value + 0.0)
  speed = value
end
function speedhack_getSpeed() return speed end

---------------------------------------------------------------------------------------------- timers and hotkeys

local timers, timer_count = {}, 0

local new_timer = class("Timer", function(get, set, methods)
  local function restart(data) data.due = native.now() + data.interval end
  function get.interval(self) return store[self].interval end
  function set.interval(self, value)
    -- Windows is not quicker either.
    store[self].interval = math.max(10, whole(value, "the interval"))
    restart(store[self])
  end
  function get.enabled(self) return store[self].enabled end
  function set.enabled(self, value)
    local data = store[self]
    data.enabled = value and true or false
    restart(data)
  end
  function get.ontimer(self) return store[self].event end
  function set.ontimer(self, value) store[self].event = event(value) end
  methods.getinterval, methods.setinterval = get.interval, set.interval
  methods.getenabled, methods.setenabled = get.enabled, set.enabled
  methods.getontimer, methods.setontimer = get.ontimer, set.ontimer
  function methods.destroy(self)
    if timers[self] then
      timers[self], timer_count = nil, timer_count - 1
      store[self].enabled = false
    end
  end
  methods.free = methods.destroy
end)

function createTimer(first, second, ...)
  if timer_count >= native.max_timers then fail("a script can have at most " .. native.max_timers .. " timers") end
  local once = type(first) == "number" and type(second) == "function"
  local interval = once and math.max(10, whole(first)) or 1000
  local self = new_timer { interval = interval, enabled = once or second == nil or second == true, due = native.now() + interval }
  if once then
    local given = pack(...)
    store[self].event = function()
      self.destroy()
      second(unpack(given, 1, given.n))
    end
  end
  timers[self], timer_count = true, timer_count + 1
  return self
end

local hotkeys, next_hotkey = {}, 0

local function keys_of(first, ...)
  local all = type(first) == "table" and first or { first, ... }
  local out = {}
  for i = 1, #all do
    out[i] = whole(all[i], "a key")
    if out[i] < 1 or out[i] > 254 then fail(out[i] .. " is not a key") end
  end
  if #out == 0 or #out > native.max_keys then fail("a hotkey has 1 to " .. native.max_keys .. " keys") end
  return out
end

local new_hotkey = class("GenericHotkey", function(get, set, methods)
  function get.onhotkey(self) return store[self].event end
  function set.onhotkey(self, value) store[self].event = event(value) end
  function get.delaybetweenactivate(self) return store[self].delay end
  function set.delaybetweenactivate(self, value) store[self].delay = whole(value, "the delay") end
  methods.setonhotkey, methods.getonhotkey = set.onhotkey, get.onhotkey
  function methods.getkeys(self) return { unpack(store[self].keys) } end
  function methods.setkeys(self, ...)
    local keys = keys_of(...)
    ask("add_hotkey", store[self].id, keys)
    store[self].keys = keys
  end
  function methods.destroy(self)
    local id = store[self].id
    if hotkeys[id] then
      hotkeys[id] = nil
      ask("remove_hotkey", id)
    end
  end
  methods.free = methods.destroy
end)

function createHotkey(f, ...)
  f = event(f)
  if not f then fail("createHotkey needs a function") end
  local keys = keys_of(...)
  next_hotkey = next_hotkey + 1
  local id = next_hotkey
  ask("add_hotkey", id, keys)
  hotkeys[id] = new_hotkey { id = id, keys = keys, event = f, delay = 0, last = -math.huge }
  return hotkeys[id]
end

for name, value in pairs(native.keys) do G[name] = value end

----------------------------------------------------------------------------------------- messages and the rest

for i, name in ipairs { "Warning", "Error", "Information", "Confirmation", "Custom" } do G["mt" .. name] = i - 1 end
for i, name in ipairs { "Yes", "No", "OK", "Cancel", "Abort", "Retry", "Ignore", "All", "NoToAll", "YesToAll", "Help", "Close" } do
  G["mb" .. name] = i - 1
end
for i, name in ipairs { "None", "OK", "Cancel", "Abort", "Retry", "Ignore", "Yes", "No", "All", "NoToAll", "YesToAll", "Close" } do
  G["mr" .. name] = i - 1
end
local RESULTS = { [0] = mrYes, mrNo, mrOK, mrCancel, mrAbort, mrRetry, mrIgnore, mrAll, mrNoToAll, mrYesToAll, mrNone, mrClose }

local function cut(value, most) return #value > most and sub(value, 1, most - 3) .. "..." or value end

function getProcessList(...) return getProcesslist(...) end
function AutoAssemble(...) return autoAssemble(...) end
function ShowMessage(...) return showMessage(...) end
function showMessage(value) ask("message", nil, cut(tostring(value), native.max_print), { mbOK }) end

function messageDialog(first, second, ...)
  local title, value, rest = nil, first, pack(second, ...)
  if type(second) == "string" then title, value, rest = first, second, pack(...) end
  local buttons = {}
  for i = 2, rest.n do
    for _, button in ipairs(type(rest[i]) == "table" and rest[i] or { rest[i] }) do
      button = whole(button, "a button")
      if not RESULTS[button] then fail(button .. " is not a button") end
      buttons[#buttons + 1] = button
    end
  end
  if #buttons == 0 then buttons[1] = mbOK end
  if #buttons > native.max_buttons then fail("a message can have at most " .. native.max_buttons .. " buttons") end
  local pressed = ask("message", title and cut(tostring(title), 200), cut(tostring(value), native.max_print), buttons)
  return pressed and RESULTS[pressed] or mrCancel
end

function print(...)
  local all = pack(...)
  for i = 1, all.n do all[i] = tostring(all[i]) end
  native.print(cut(concat(all, "\t", 1, all.n), native.max_print))
end
function printf(...) print(format(...)) end

function sleep(ms) native.sleep(math.max(0, whole(ms, "the time"))) end
function getTickCount() return floor(native.now()) | 0 end
function getCEVersion() return 7.5 end
function inMainThread() return true end
function synchronize(f, ...) return f(...) end
function queue(f, ...) f(...) end
function checkSynchronize() end
function processMessages() native.pump() end
function closeCE() ask("close") end
do
  local said = false
  function beep()
    if not said then print("beep (Stopar makes no sound)") end
    said = true
  end
end
function object_destroy(object) if object ~= nil then object.destroy() end end

---------------------------------------------------------------------------------- keys held down, and web pages

function isKeyPressed(key)
  key = whole(key, "a key")
  if key < 1 or key > 254 then fail(key .. " is not a key") end
  return (ask("key_state", key))
end

function shellExecute(target, parameters, folder)
  target = text(target, "the address")
  for _, more in ipairs { parameters or "", folder or "" } do
    if more ~= "" then fail("shellExecute: scripts cannot start programs, only ask to open a web page") end
  end
  ask("open_link", target)
end
ShellExecute = shellExecute

------------------------------------------------------------------------------------------------- the script's menu

local menu_root, menu_items, next_item = nil, {}, 0

-- Tells Stopar about the whole menu. Items that were not added to it anywhere are only known here.
local function show_menu(changed)
  local top = changed
  while store[top].parent do top = store[top].parent end
  if top ~= menu_root then return end
  local out = {}
  menu_items = {}
  local function walk(item, depth)
    for _, child in ipairs(store[item].children) do
      local data = store[child]
      if data.visible then
        if #out >= native.max_items then fail("a script can add at most " .. native.max_items .. " items to its menu") end
        if depth > native.max_menu_depth then fail("the menu of a script is too deep") end
        menu_items[data.id] = child
        out[#out + 1] = {
          id = data.id, depth = depth, caption = data.caption, keys = data.keys, enabled = data.enabled, checked = data.checked,
        }
        walk(child, depth + 1)
      end
    end
  end
  walk(menu_root, 0)
  ask("menu", out)
end

-- Shortcuts as Delphi writes them: the key, and Shift, Ctrl and Alt as bits.
local SHORT = { INS = 45, DEL = 46, ESC = 27, ENTER = 13, BKSP = 8, PGUP = 33, PGDN = 34 }
function textToShortCut(value)
  local bits, key = 0, 0
  for word in text(value, "the shortcut"):upper():gmatch("[^+%s]+") do
    if word == "CTRL" then bits = bits | 0x4000
    elseif word == "SHIFT" then bits = bits | 0x2000
    elseif word == "ALT" then bits = bits | 0x8000
    else key = SHORT[word] or native.keys["VK_" .. word] or 0 end
  end
  return key == 0 and 0 or bits | key
end

local new_item = class("MenuItem", function(get, set, methods)
  local function property(name, convert)
    get[name] = function(self) return store[self][name] end
    set[name] = function(self, value)
      value = convert(value)
      if store[self][name] == value then return end
      store[self][name] = value
      show_menu(self)
    end
  end
  local function flag(value) return value and true or false end
  property("caption", function(value)
    value = text(value, "the caption")
    if (utf8.len(value) or #value) > native.max_caption then
      fail("a caption can have at most " .. native.max_caption .. " characters")
    end
    return value
  end)
  property("enabled", flag)
  property("checked", flag)
  property("visible", flag)
  function get.autocheck(self) return store[self].autocheck end
  function set.autocheck(self, value) store[self].autocheck = flag(value) end
  function get.shortcut(self) return store[self].shortcut end
  function set.shortcut(self, value)
    if type(value) == "string" then value = textToShortCut(value) end
    value = whole(value, "the shortcut")
    local keys = {}
    if value & 0x4000 ~= 0 then keys[#keys + 1] = 17 end
    if value & 0x2000 ~= 0 then keys[#keys + 1] = 16 end
    if value & 0x8000 ~= 0 then keys[#keys + 1] = 18 end
    if value & 0xFF ~= 0 then keys[#keys + 1] = value & 0xFF else keys = {} end
    store[self].shortcut, store[self].keys = value, keys
    show_menu(self)
  end
  function get.onclick(self) return store[self].event end
  function set.onclick(self, value) store[self].event = event(value) end
  function get.name(self) return store[self].name or "" end
  function set.name(self, value) store[self].name = text(value, "the name") end
  function get.parent(self) return store[self].parent end
  function get.count(self) return #store[self].children end
  function get.item(self, i)
    local child = store[self].children[whole(i, "the index") + 1]
    if not child then fail("the menu has no item " .. i .. ", it only holds what scripts have added") end
    return child
  end
  function get.items(self) return self end

  local function detach(self)
    local parent = store[self].parent
    if not parent then return end
    local all = store[parent].children
    for i = #all, 1, -1 do
      if all[i] == self then remove(all, i) end
    end
    store[self].parent = nil
    show_menu(parent)
  end
  function methods.insert(self, index, item)
    local data = store[item]
    if not data or not data.children then fail("only items from createMenuItem can be in a menu") end
    local above = self
    while above do
      if above == item then fail("an item cannot be inside of itself") end
      above = store[above].parent
    end
    detach(item)
    local all = store[self].children
    insert(all, math.max(1, math.min(#all + 1, whole(index, "the index") + 1)), item)
    data.parent = self
    show_menu(self)
  end
  function methods.add(self, item) methods.insert(self, #store[self].children, item) end
  function methods.clear(self)
    for _, child in ipairs(store[self].children) do store[child].parent = nil end
    store[self].children = {}
    show_menu(self)
  end
  methods.destroy, methods.free = detach, detach
  function methods.delete(self, index)
    if index == nil then detach(self) else detach(get.item(self, index)) end
  end
  function methods.doclick(self)
    local data = store[self]
    if data.autocheck then set.checked(self, not data.checked) end
    if data.event then data.event(self) end
  end
  methods.getcaption, methods.setcaption, methods.setonclick = get.caption, set.caption, set.onclick
  methods.getcount, methods.getitem = get.count, get.item
end)

-- As in Cheat Engine, the item still has to be added somewhere.
function createMenuItem()
  next_item = next_item + 1
  return new_item {
    id = next_item, caption = "", children = {}, keys = {}, shortcut = 0, enabled = true, checked = false,
    visible = true, autocheck = false,
  }
end
menu_root = createMenuItem()

-- What is left of the main window: a place for the script's own menu. Tables also hide panels of Cheat Engine, which
-- are not here, and change its title; that is left out, once with a note.
do
  local said = {}
  local why = native.missing_in_window("")
  local function strict(name, get, set)
    return setmetatable({}, {
      __index = function(_, key)
        local f = get[lower(tostring(key))]
        if not f then fail(name .. "." .. tostring(key) .. ": " .. why) end
        return f()
      end,
      __newindex = function(_, key)
        local what = name .. "." .. tostring(key)
        if not set[lower(tostring(key))] then fail(what .. ": " .. why) end
        if not said[what] then print(what .. " is left out, a script does not change the window of Stopar") end
        said[what] = true
      end,
      __metatable = false, __name = name,
    })
  end
  local menu = strict("getMainForm().Menu", { items = function() return menu_root end }, {})
  local get = { menu = function() return menu end, caption = function() return "Stopar" end }
  for _, name in ipairs { "Panel4", "Panel5", "Splitter1" } do
    local panel = strict("getMainForm()." .. name, { visible = function() return true end }, { visible = true })
    get[lower(name)] = function() return panel end
  end
  MainForm = strict("getMainForm()", get, { caption = true })
  function getMainForm() return MainForm end
end

---------------------------------------------------------------------------------------------------- older names

local function older(prefix, names)
  for name, member in pairs(names) do
    G[prefix .. name] = function(object, ...)
      if store[object] == nil then fail(prefix .. name .. ": the first value is not an object of this script") end
      return object[member](...)
    end
  end
end

older("addresslist_", {
  getCount = "getCount", getMemoryRecord = "getMemoryRecord", getMemoryRecordByID = "getMemoryRecordByID",
  getMemoryRecordByDescription = "getMemoryRecordByDescription", createMemoryRecord = "createMemoryRecord",
})
older("memoryrecord_", {
  getID = "getID", getDescription = "getDescription", setDescription = "setDescription", getAddress = "getAddress",
  setAddress = "setAddress", getType = "getType", setType = "setType", getValue = "getValue", setValue = "setValue",
  getScript = "getScript", isActive = "isActive", setActive = "setActive", appendToEntry = "appendToEntry", delete = "delete",
})
function memoryrecord_freeze(entry) entry.Active = true end
function memoryrecord_unfreeze(entry) entry.Active = false end
function memoryrecord_isSelected() return false end
function memoryrecord_onActivate(entry, f) entry.OnActivate = f end
function memoryrecord_onDeactivate(entry, f) entry.OnDeactivate = f end
older("timer_", {
  setInterval = "setInterval", getInterval = "getInterval", onTimer = "setOnTimer", setEnabled = "setEnabled",
  getEnabled = "getEnabled",
})
older("generichotkey_", { setKeys = "setKeys", onHotkey = "setOnHotkey" })
local strings = {
  add = "add", clear = "clear", delete = "delete", getText = "getText", setText = "setText", indexOf = "indexOf",
  insert = "insert", getCount = "getCount", remove = "remove", getString = "getString", setString = "setString",
}
older("strings_", strings)
older("stringlist_", {
  getCount = "getCount", getString = "getString", setString = "setString", add = "add", clear = "clear",
  getSorted = "getSorted", setSorted = "setSorted",
})

----------------------------------------------------------------------------------- what Stopar does not support

for _, value in pairs(G) do
  if type(value) == "function" then builtin[value] = true end
end

-- A known function that is missing is there and says why it does not work. A name nobody knows is nil, as always.
setmetatable(G, {
  __index = function(_, name)
    local why = type(name) == "string" and native.missing(name)
    if not why then return nil end
    local function refuse() fail(name .. ": " .. why) end
    local stub = setmetatable({}, {
      __call = refuse, __index = refuse, __newindex = refuse, __len = refuse, __metatable = false,
      __tostring = function() return name .. " (not supported)" end,
    })
    return stub
  end,
  __metatable = false,
})

---------------------------------------------------------------------------------------------- for the process itself

local host = { record = record }

function host.command(name, inside, check)
  local f = commands[name]
  if not f then return nil end
  return f(inside, check)
end

function host.toggle(key, on, before)
  local mine = handlers[key]
  local f = mine and mine[on and "on" or "off"]
  if not f then return true end
  return f(mine.record, before, not before == on)
end

function host.hotkey(id)
  local hotkey = hotkeys[id]
  if not hotkey then return end
  local data, now = store[hotkey], native.now()
  if now - data.last < data.delay then return end
  data.last = now
  if data.event then data.event(hotkey) end
end

function host.menu(id)
  local item = menu_items[id]
  if item and store[item].enabled then item.doClick() end
end

function host.opened(name, pid)
  process = name
  local f = rawget(G, "onOpenProcess")
  if pid and type(f) == "function" then f(pid) end
end
function host.set_process(name) process = name end

-- When the next timer is due.
function host.due()
  local first
  for timer in next, timers do
    local data = store[timer]
    if data.enabled and data.event and not data.running and (not first or data.due < first) then first = data.due end
  end
  return first
end

-- Runs one timer that is due. When it takes longer than its interval, the ticks in between are left out.
function host.fire(now)
  local best
  for timer in next, timers do
    local data = store[timer]
    if data.enabled and data.event and not data.running and data.due <= now and (not best or data.due < store[best].due) then
      best = timer
    end
  end
  if not best then return end
  local data = store[best]
  data.running = true
  local ok, why = pcall(data.event, best)
  data.running = false
  data.due = native.now() + data.interval
  if not ok then
    -- It would only fail again and again.
    data.enabled = false
    error(why, 0)
  end
end

return host
