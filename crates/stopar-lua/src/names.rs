//! Names of the Lua functions of Cheat Engine: which of them work here, what they let a script do, and why others
//! do not work. The names are from its public documentation, `celua.txt`; how the functions behave follows from the
//! same text.

use std::{collections::HashMap, sync::LazyLock};

/// What a script can do. The user sees these before it runs, and Stopar refuses a script what was not shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Ability {
    Read,
    Write,
    /// Adds code to the game, which nothing limits.
    Code,
    Speed,
    /// Turns entries of the table on and off. Together with scripts in the table this means [`Ability::Code`] too.
    Toggle,
    Table,
    Search,
    Names,
    Process,
    Repeat,
    Keys,
    /// Asks whether keys are held down. Which ones is in the question too.
    KeyState,
    Messages,
    Menu,
    Links,
}

impl Ability {
    pub const ALL: [Self; 15] = [
        Self::Read,
        Self::Write,
        Self::Code,
        Self::Speed,
        Self::Toggle,
        Self::Table,
        Self::Search,
        Self::Names,
        Self::Process,
        Self::Repeat,
        Self::Keys,
        Self::KeyState,
        Self::Messages,
        Self::Menu,
        Self::Links,
    ];
}

/// Why a function does not work.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Missing {
    Windows,
    /// Parts of the window of Cheat Engine that have no counterpart here, or that a script must not change.
    MainWindow,
    Mono,
    Files,
    System,
    Threads,
    Debugger,
    Kernel,
    EntryHotkeys,
    Keyboard,
    OwnMemory,
    RunsCode,
    Disassembler,
    Events,
    Rest,
}

impl Missing {
    /// The end of a sentence that starts with the name of the function.
    pub fn why(self) -> &'static str {
        match self {
            Missing::Windows => "Stopar does not show windows from Lua yet",
            Missing::MainWindow => "a script cannot change the window of Stopar, only add items to its own menu",
            Missing::Mono => "Stopar has no Mono functions",
            Missing::Files => "scripts have no access to files",
            Missing::System => "scripts have no access to the system and the network",
            Missing::Threads => "Stopar has no threads in Lua",
            Missing::Debugger => "Stopar has no debugger for Lua",
            Missing::Kernel => "Stopar does not work in the kernel",
            Missing::EntryHotkeys => "Stopar does not know the keys of entries",
            Missing::Keyboard => "scripts can neither press keys nor move the mouse",
            Missing::OwnMemory => "scripts have no access to the memory of Stopar",
            Missing::RunsCode => "Stopar does not call functions of the game",
            Missing::Disassembler => "Stopar has no disassembler for Lua",
            Missing::Events => "Stopar never calls it",
            Missing::Rest => "Stopar does not support it",
        }
    }

    /// The sandbox forbids it, whatever Stopar will learn.
    pub fn is_blocked(self) -> bool {
        matches!(self, Missing::Files | Missing::System | Missing::OwnMemory | Missing::Keyboard)
    }
}

use Ability::*;

/// Functions that work.
#[rustfmt::skip]
const WORKING: &[(&str, &[Ability])] = &[
    ("readByte", &[Read]), ("readShortInteger", &[Read]), ("readSmallInteger", &[Read]), ("readInteger", &[Read]),
    ("readQword", &[Read]), ("readPointer", &[Read]), ("readFloat", &[Read]), ("readDouble", &[Read]),
    ("readBytes", &[Read]), ("readString", &[Read]),
    ("writeByte", &[Write]), ("writeShortInteger", &[Write]), ("writeSmallInteger", &[Write]), ("writeInteger", &[Write]),
    ("writeQword", &[Write]), ("writePointer", &[Write]), ("writeFloat", &[Write]), ("writeDouble", &[Write]),
    ("writeBytes", &[Write]), ("writeString", &[Write]),
    ("getAddress", &[Names]), ("getAddressSafe", &[Names]), ("GetAddress", &[Names]), ("getNameFromAddress", &[Names]),
    ("inModule", &[Names]), ("getModuleSize", &[Names]), ("registerSymbol", &[Names]), ("unregisterSymbol", &[Names]),
    ("errorOnLookupFailure", &[]), ("reinitializeSymbolhandler", &[]), ("waitForExports", &[]), ("waitForSections", &[]),
    ("waitforsymbols", &[]), ("waitForPDB", &[]),
    ("AOBScan", &[Search]), ("AOBScanUnique", &[Search]), ("AOBScanModuleUnique", &[Search]),
    ("openProcess", &[Process]), ("OpenProcess", &[Process]), ("getProcessList", &[Process]), ("getProcessIDFromProcessName", &[Process]),
    ("getProcesslist", &[Process]), ("getAutoAttachList", &[Process]), ("getOpenedProcessID", &[]),
    ("targetIs64Bit", &[]), ("targetIsX86", &[]), ("targetIsArm", &[]), ("targetIsAndroid", &[]), ("targetIsRosetta", &[]),
    ("cheatEngineIs64Bit", &[]), ("getPointerSize", &[]), ("getOperatingSystem", &[]),
    ("getAddressList", &[Table]), ("AddressList", &[Table]),
    ("addresslist_getCount", &[Table]), ("addresslist_getMemoryRecord", &[Table]),
    ("addresslist_getMemoryRecordByDescription", &[Table]), ("addresslist_getMemoryRecordByID", &[Table]),
    ("addresslist_createMemoryRecord", &[Table]),
    ("memoryrecord_getID", &[Table]), ("memoryrecord_getDescription", &[Table]), ("memoryrecord_setDescription", &[Table]),
    ("memoryrecord_getAddress", &[Table]), ("memoryrecord_setAddress", &[Table]), ("memoryrecord_getType", &[Table]),
    ("memoryrecord_setType", &[Table]), ("memoryrecord_getValue", &[Table, Read]), ("memoryrecord_setValue", &[Table, Write]),
    ("memoryrecord_getScript", &[Table]), ("memoryrecord_isActive", &[Table]), ("memoryrecord_isSelected", &[Table]),
    ("memoryrecord_freeze", &[Toggle]), ("memoryrecord_unfreeze", &[Toggle]), ("memoryrecord_setActive", &[Toggle]),
    ("memoryrecord_appendToEntry", &[Table]), ("memoryrecord_delete", &[Table]),
    ("memoryrecord_onActivate", &[Table]), ("memoryrecord_onDeactivate", &[Table]),
    ("autoAssemble", &[Code]), ("AutoAssemble", &[Code]), ("autoAssembleCheck", &[]), ("registerAutoAssemblerCommand", &[Code]),
    ("unregisterAutoAssemblerCommand", &[Code]), ("speedhack_setSpeed", &[Speed]), ("speedhack_getSpeed", &[]),
    ("createTimer", &[Repeat]), ("timer_setInterval", &[Repeat]), ("timer_onTimer", &[Repeat]), ("timer_setEnabled", &[Repeat]),
    ("timer_getInterval", &[]), ("timer_getEnabled", &[]),
    ("createHotkey", &[Keys]), ("generichotkey_setKeys", &[Keys]), ("generichotkey_onHotkey", &[Keys]),
    ("isKeyPressed", &[KeyState]), ("textToShortCut", &[]),
    ("getMainForm", &[]), ("MainForm", &[]), ("createMenuItem", &[Menu]),
    ("shellExecute", &[Links]), ("ShellExecute", &[Links]),
    ("sleep", &[]), ("showMessage", &[Messages]), ("ShowMessage", &[Messages]), ("messageDialog", &[Messages]), ("print", &[]), ("printf", &[]),
    ("getCEVersion", &[]), ("getTickCount", &[]), ("beep", &[]), ("closeCE", &[]), ("processMessages", &[]),
    ("inMainThread", &[]), ("synchronize", &[]), ("queue", &[]), ("checkSynchronize", &[]),
    ("createStringlist", &[]), ("createStringList", &[]), ("object_destroy", &[]),
    ("strings_add", &[]), ("strings_clear", &[]), ("strings_delete", &[]), ("strings_getText", &[]), ("strings_setText", &[]),
    ("strings_indexOf", &[]), ("strings_insert", &[]), ("strings_getCount", &[]), ("strings_remove", &[]),
    ("strings_getString", &[]), ("strings_setString", &[]), ("stringlist_getCount", &[]), ("stringlist_getString", &[]),
    ("stringlist_setString", &[]), ("stringlist_add", &[]), ("stringlist_clear", &[]), ("stringlist_getSorted", &[]),
    ("stringlist_setSorted", &[]),
    ("bOr", &[]), ("bXor", &[]), ("bAnd", &[]), ("bShl", &[]), ("bShr", &[]), ("bNot", &[]), ("signExtend", &[]),
    ("wordToByteTable", &[]), ("dwordToByteTable", &[]), ("qwordToByteTable", &[]), ("floatToByteTable", &[]),
    ("doubleToByteTable", &[]), ("stringToByteTable", &[]), ("wideStringToByteTable", &[]), ("byteTableToWord", &[]),
    ("byteTableToDword", &[]), ("byteTableToQword", &[]), ("byteTableToFloat", &[]), ("byteTableToDouble", &[]),
    ("byteTableToString", &[]), ("byteTableToWideString", &[]),
    ("onOpenProcess", &[]),
];

/// Properties and methods of objects that let a script do something. Whatever is written another way is refused.
const MEMBERS: &[(&str, &[Ability])] = &[
    ("active", &[Toggle]),
    ("setactive", &[Toggle]),
    ("value", &[Read, Write]),
    ("getvalue", &[Read]),
    ("setvalue", &[Write]),
    ("numericalvalue", &[Read]),
    // They follow pointers.
    ("currentaddress", &[Read]),
    ("getcurrentaddress", &[Read]),
    ("addressstring", &[Read]),
    // An object from elsewhere, for example given to an event.
    ("getmemoryrecord", &[Table]),
    ("getmemoryrecordbydescription", &[Table]),
    ("getmemoryrecordbyid", &[Table]),
    ("creatememoryrecord", &[Table]),
    ("onactivate", &[Table]),
    ("ondeactivate", &[Table]),
];

const MISSING: &[(Missing, &str)] = &[
    (
        Missing::MainWindow,
        "createMainMenu createPopupMenu getMemoryViewForm getSettingsForm getApplication getLuaEngine hideAllCEWindows \
         unhideMainCEwindow",
    ),
    (
        Missing::Windows,
        "createForm createFormFromFile createFormFromStream createButton createCalendar createCheckBox createColorBox \
         createColorDialog createComboBox createEdit createFindDialog createFont createGroupBox createImage \
         createImageList createLabel createListBox createListView createMemo createOpenDialog createPaintBox \
         createPanel createPicture createProgressBar createRadioGroup createSaveDialog createSelectDirectoryDialog \
         createSplitter createToggleBox createTrackBar createTreeView createCECustomButton createBitmap createPNG \
         createJpeg createIcon createDiagram createSynEdit createVirtualStringTree createComponentClass getForm \
         getFormCount getProperty setProperty getPropertyList getMethodProperty setMethodProperty inputQuery \
         showSelectionList setProgressState setProgressValue registerFormAddNotification \
         unregisterFormAddNotification createD3DHook createClass inheritsFromComponent inheritsFromControl \
         inheritsFromObject inheritsFromWinControl supportCheatEngine fuckCheatEngine",
    ),
    (
        Missing::Files,
        "readRegionFromFile writeRegionToFile createFileStream createTableFile findTableFile loadTable saveTable \
         signTable fileExists deleteFile getFileList getDirectoryList getFileVersion md5file getCheatEngineDir \
         getAutorunPath getTempFolder getTranslationFolder openFileAsProcess saveOpenedFile getOpenedFileSize \
         loadModule loadPlugin loadFontFromStream unloadLoadedFont loadPOFile createXMLDocument \
         createXMLDocumentFromFile createXMLDocumentFromStream createSQLite3Connection createODBCConnection \
         createSQLQuery createSQLTransaction setSQLiteLibraryName playSound extractFilePath dofile loadfile io require \
         package",
    ),
    (
        Missing::System,
        "runCommand createProcess getInternet connectToCEServer connectToPipe createPipe \
         openLuaServer isConnectedToCEServer getCEServerInterface getCEServerPath sendMessage findWindow getWindow \
         getWindowCaption getWindowClassName getWindowProcessID getWindowlist getForegroundWindow \
         getForegroundProcess hookWndProc unhookWndProc getUserRegistryEnvironmentVariable \
         setUserRegistryEnvironmentVariable getHandleList closeRemoteHandle duplicateHandle getScreenCanvas getPixel \
         getMousePos setMousePos readFromClipboard writeToClipboard speak speakEnglish outputDebugString \
         getScreenDPI getScreenHeight getScreenWidth getSystemMetrics getWorkAreaHeight getWorkAreaWidth",
    ),
    (
        Missing::Keyboard,
        "keyDown keyUp doKeyPress mouse_event getXBox360ControllerState setXBox360ControllerVibration \
         setGlobalKeyPollInterval setGlobalDelayBetweenHotkeyActivation getHotkeyHandlerThread",
    ),
    (
        Missing::Threads,
        "createThread createThreadNewState createThreadSuspended createNativeThread createCriticalSection createEvent \
         createSemaphore createMultiReadExclusiveWriteSynchronizer getThreadlist",
    ),
    (
        Missing::Debugger,
        "debugProcess detachIfPossible debugger_onBreakpoint debugger_onModuleLoad getCurrentDebuggerInterface pause \
         unpause debug",
    ),
    (
        Missing::OwnMemory,
        "readBytesLocal readDoubleLocal readFloatLocal readIntegerLocal readPointerLocal readQwordLocal \
         readSmallIntegerLocal readStringLocal writeBytesLocal writeDoubleLocal writeFloatLocal writeIntegerLocal \
         writePointerLocal writeQwordLocal writeSmallIntegerLocal writeStringLocal allocateSharedMemoryLocal \
         getCheatEngineProcessID integerToUserData userDataToInteger executeCodeLocal executeCodeLocalEx",
    ),
    (
        Missing::RunsCode,
        "executeCode executeCodeEx executeMethod createExecuteCodeExStub createExecuteMethodStub createRemoteThread \
         createRemoteExecutor injectDLL injectLibrary injectDotNetDLL allocateMemory deAlloc allocateSharedMemory \
         setMemoryProtection fullAccess createSection mapViewOfSection unMapViewOfSection copyMemory mapMemory \
         unmapMemory compile compileFiles compileCS compileTCCLib addCIncludePath removeCIncludePath \
         dotNetExecuteClassMethod",
    ),
    (
        Missing::Disassembler,
        "disassemble disassembleBytes createDisassembler getDefaultDisassembler getVisibleDisassembler \
         splitDisassembledString getInstructionSize getPreviousOpcode assemble getComment setComment getHeader \
         setHeader registerAssembler unregisterAssembler registerGlobalDisassembleOverride \
         unregisterGlobalDisassembleOverride createRipRelativeScanner createCodeFilter getDissectCode \
         generateAPIHookScript generateAOBInjectionScript generateCodeInjectionScript generateFullInjectionScript",
    ),
    (
        Missing::Kernel,
        "enableKernelSymbols allocateKernelMemory freeKernelMemory readProcessMemoryCR3 writeProcessMemoryCR3 \
         getPhysicalAddressCR3 enableDRM activateProtection cpuid",
    ),
    (
        Missing::Events,
        "onMemRecPreExecute onMemRecPostExecute onTableLoad onLuaError onPointerMapGenerationStart \
         onPointerMapGenerationFinish onAutoGuess onAPIPointerChange registerSpeedhackCallbacks \
         unregisterSpeedhackCallbacks",
    ),
    (
        Missing::Rest,
        "UTF8ToAnsi ansiToUTF8 convertToUTF8 enumModules enumMemoryRegions enumRegisteredSymbols enumDomains \
         deleteAllRegisteredSymbols getSymbolInfo registerSymbolLookupCallback unregisterSymbolLookupCallback \
         registerAddressLookupCallback unregisterAddressLookupCallback registerAutoAssemblerPrologue \
         unregisterAutoAssemblerPrologue registerAutoAssemblerTemplate unregisterAutoAssemblerTemplate \
         registerEXETrainerFeature unregisterEXETrainerFeature registerLuaFunctionHighlight \
         unregisterLuaFunctionHighlight createMemScan createFoundList getCurrentMemscan createStringStream \
         createMemoryStream createStructure createStructureForm createStructureFromName getStructure \
         getStructureCount createSymbolList createRef getRef destroyRef md5memory stringToMD5String \
         byteTableToExtended extendedToByteTable getRTTIClassName inSystemModule getOpenedProcessHandle setPointerSize \
         setAssemblerMode getCheatEngineFileVersion getFreezeTimer getUpdateTimer getUniqueAOB reinitializeDotNetSymbolhandler \
         waitForDotNet enableWindowsSymbols encodeFunction encodeFunctionEx decodeFunction resetLuaState \
         convertKeyComboToString shortCutToText getGlobalVariable setGlobalVariable getCPUCount \
         compareMemory getCommonModuleList createCheatComponent translate translateID darkMode",
    ),
];

/// Older names and extensions, by how they start.
const PREFIXES: &[(&str, Missing)] = &[
    ("mono_", Missing::Mono),
    ("dotnet_", Missing::Mono),
    ("form_", Missing::Windows),
    ("control_", Missing::Windows),
    ("wincontrol_", Missing::Windows),
    ("listbox_", Missing::Windows),
    ("combobox_", Missing::Windows),
    ("checkbox_", Missing::Windows),
    ("togglebox_", Missing::Windows),
    ("groupbox_", Missing::Windows),
    ("radiogroup_", Missing::Windows),
    ("button_", Missing::Windows),
    ("label_", Missing::Windows),
    ("edit_", Missing::Windows),
    ("memo_", Missing::Windows),
    ("panel_", Missing::Windows),
    ("image_", Missing::Windows),
    ("trackbar_", Missing::Windows),
    ("progressbar_", Missing::Windows),
    ("component_", Missing::Windows),
    ("cheatcomponent_", Missing::Windows),
    ("canvas_", Missing::Windows),
    ("menuitem_", Missing::MainWindow),
    ("menuItem_", Missing::MainWindow),
    ("menu_", Missing::MainWindow),
    ("memoryrecordhotkey_", Missing::EntryHotkeys),
    ("memoryrecord_getHotkey", Missing::EntryHotkeys),
    ("memscan_", Missing::Rest),
    ("foundlist_", Missing::Rest),
    ("stream_", Missing::Files),
    ("tablefile_", Missing::Files),
    ("dbk_", Missing::Kernel),
    ("dbvm_", Missing::Kernel),
    ("debug_", Missing::Debugger),
    ("thread_", Missing::Threads),
];

const MONO: &[&str] = &["LaunchMonoDataCollector", "launchMonoDataCollector", "mono_initialize"];

/// Members of the main window that work: its menu, and what only changes how Cheat Engine looks, which is left out.
const MAIN_WINDOW: [&str; 5] = ["menu", "caption", "panel4", "panel5", "splitter1"];

/// Why a member of the main window does not work, if it does not.
pub fn missing_in_main_window(name: &str) -> Option<Missing> {
    (!MAIN_WINDOW.iter().any(|n| name.eq_ignore_ascii_case(n))).then_some(Missing::MainWindow)
}

/// Properties of entries and of the table that have no meaning here, in small letters.
const UNSUPPORTED: [&str; 17] = [
    "allowincrease",
    "allowdecrease",
    "ongetdisplayvalue",
    "onvaluechanged",
    "onvaluechangedbyuser",
    "ondestroy",
    "dropdownlinked",
    "dropdownlinkedmemrec",
    "dropdownlist",
    "dropdownreadonly",
    "customtypename",
    "binary",
    "ondescriptionchange",
    "onaddresschange",
    "ontypechange",
    "onvaluechange",
    "onautoassembleredit",
];

/// Members of objects that tell what a table needs, reported before anything runs.
const MISSING_MEMBERS: &[(&str, Missing)] = &[
    ("getHotkeyByID", Missing::EntryHotkeys),
    ("getHotkey", Missing::EntryHotkeys),
    ("createHotkey", Missing::EntryHotkeys),
    ("HotkeyCount", Missing::EntryHotkeys),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Known {
    /// It works, and lets the script do this.
    Works(&'static [Ability]),
    Missing(Missing),
}

/// What is known about a global name.
pub fn global(name: &str) -> Option<Known> {
    static LISTED: LazyLock<HashMap<&str, Known>> = LazyLock::new(|| {
        let missing = |(why, names): &(Missing, &'static str)| {
            let why = Known::Missing(*why);
            names.split_ascii_whitespace().map(move |name| (name, why)).collect::<Vec<_>>()
        };
        let mono = MONO.iter().map(|name| (*name, Known::Missing(Missing::Mono)));
        let working = WORKING.iter().map(|(name, abilities)| (*name, Known::Works(abilities)));
        MISSING.iter().flat_map(missing).chain(mono).chain(working).collect()
    });
    if let Some(known) = LISTED.get(name) {
        return Some(*known);
    }
    PREFIXES.iter().find(|(start, _)| name.starts_with(start)).map(|(_, why)| Known::Missing(*why))
}

/// What a name behind a dot lets a script do. Case does not matter there.
pub fn member(name: &str) -> &'static [Ability] {
    MEMBERS.iter().find(|(n, _)| name.eq_ignore_ascii_case(n)).map_or(&[], |(_, abilities)| abilities)
}

pub fn missing_member(name: &str) -> Option<Missing> {
    MISSING_MEMBERS.iter().find(|(n, _)| name.eq_ignore_ascii_case(n)).map(|(_, why)| *why)
}

/// A property a script cannot set, whatever its case.
pub fn is_unsupported(property: &str) -> bool {
    UNSUPPORTED.iter().any(|name| property.eq_ignore_ascii_case(name))
}

/// All functions that work, for tests and the documentation.
pub fn working() -> impl Iterator<Item = &'static str> {
    WORKING.iter().map(|(name, _)| *name)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn each_name_is_listed_once() {
        let mut seen = HashSet::new();
        let missing = MISSING.iter().flat_map(|(_, names)| names.split_ascii_whitespace());
        for name in working().chain(missing) {
            assert!(seen.insert(name), "{name}");
        }
    }

    #[test]
    fn reasons() {
        assert_eq!(global("readInteger"), Some(Known::Works(&[Read])));
        assert_eq!(global("createMainMenu"), Some(Known::Missing(Missing::MainWindow)));
        assert_eq!(global("form_show"), Some(Known::Missing(Missing::Windows)));
        assert_eq!(global("mono_findClass"), Some(Known::Missing(Missing::Mono)));
        assert_eq!(global("myFunction"), None);
        assert_eq!(member("Active"), &[Toggle]);
    }
}
