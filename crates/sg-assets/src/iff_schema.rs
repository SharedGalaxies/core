//! Which parts of a game file name other files.
//!
//! An IFF chunk is a packed run of numbers and strings with nothing in it that says which is which:
//! the four bytes of an integer can read as a one-letter name. The client knows from the form that
//! a chunk is in, and from its version, what to read. This module holds the same knowledge, for
//! every chunk in which the client reads the name of a file.

use std::collections::HashMap;
use std::ops::Range;
use std::sync::LazyLock;

/// What a string in a chunk names.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NameKind {
    /// A file, by its path or by the part that follows a folder that the client adds.
    File,
    /// A shader of a terrain or sprite. The client adds the folder and the extension where the name
    /// does not have them.
    Shader,
    /// A terrain's plant, without folder.
    TerrainPlant,
    /// A terrain's bitmap, without folder and extension.
    TerrainBitmap,
    /// A string table, without folders and extension.
    StringTable,
}

/// A string that names a file, and where the chunk holds it, without its terminator.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct NameField {
    pub(crate) range: Range<usize>,
    pub(crate) kind: NameKind,
}

/// What the client reads in each chunk that names files.
///
/// A line is a form (after a slash, if it takes the outer one to tell), the versions, the chunks and
/// what they hold up to the last name:
///
/// - a number: that many bytes that are not text
/// - `s`: a string that does not name a file
/// - `f`: a [`NameKind::File`]
/// - `shader`: a [`NameKind::Shader`]
/// - `plant`, `bitmap`: what a terrain names
/// - `n( … )`: a 32-bit count, and that many times what is between the parentheses
/// - `*( … )`: the same up to the end of the chunk
/// - `|`: a place where the chunk may end
const CHUNKS: &str = "
APT             *     NAME            f
MLOD            *     NAME            f
DTLA/DATA       *     CHLD            4 f
CMPA            *     PART            f
FLOR            *     DATA            1 | f
SPS             *     NAME            f
SPRT            *     0000            32 shader
BEAM            *     0000            24 f
MKAT            *     INFO            8 f
LSAT            *     BASE,ASND       f
BLAD            *     SHDR            f
PLNT            *     SURF,CLOD       4 f
PLNT            *     HALO            f

SMAT            1-2   INFO            8 f
SMAT            *     MSGN            *( f )
SMAT            *     SKTI            *( f s )
SMAT            *     LATX            2 *( f f )
SKMG            *     SKTM            *( f )
PSDT            *     NAME            f
TRTS            *     TRT             f
LATT            *     INFO            f
PXAT            *     INFO            f
PXAT            *     PPTR            s f s s

SSHT,CSHD       *     NAME            f
TXM             *     NAME            f
TFAC            *     PAL             s 1 4 f
MATR            0     AMCL,DFCL,EMCL  s f
MATR            1     AMCL,DFCL,EMCL  s 1 f
CSHD/TXTR       *     DATA            2 *( f )
SWSH,SWTS       *     NAME            f
SWTS            *     TEXT            4 f
PPSH            *     DATA            1 f
PVSH            *     0000            f

CELL            1     DATA            5 f
CELL            2-3   DATA            5 f 1 | f
CELL            4-5   DATA            5 s f 1 | f
INLY            *     NODE            f

EMTR            5     0000            s 33 f
EMTR            6     0000            s 32 f
EMTR            7-8   0000            s 44 f
EMTR            9-14  0000            s 48 f
PTEX,PTMH,PATT  *     0000            f
SWSH            *     0000            20 f f f
LEFX            *     0000            4 f f f

CLEF            1-3   CPAP,PSND,FFBK  f
CLDF            *     ASND,CHLD,CHL2,HOBJ,IHOB  f
CLDF            *     CEFT,CSND,EVNT  s f
CLDF            *     HLOB,LOBJ       4 f
CLDF            *     SUNT            f s 4 f
CLDF            *     TURR            f s 4 f s 12 f
DAMA            *     INFO            8 f
DAMA            *     APPR,ASND       f
ONOF,BANR,FLAG  *     APPR            f
CONT            *     INFO            s s s f
GLOW            *     INFO            s s f f
INTS            *     INFO            s f
VGEF            *     INFO            1 f s f
VLEF            *     INFO            s s f
VTHR            *     HOBJ            f
VTHR            *     VSND            s *( f )
WEAR            *     MESH,OBJT       f
WEAR            *     PALV            s f
WING            *     DATA            f 8 f
DSTR            *     INFO            f
DSEF            *     INFO            4 f | 4 f
SXPL            *     SEDF            f
ASNL            *     SDAS            f
SDOL            *     SDOE            f f s

SD2D            *     0000,0001,0002,0003  n( f )
GMUS            *     DETH,ENTR,EXIT,INCP,SENT,SEXI,WATR  f

PTAT            13-15 DATA            s 24 shader
SGRP            0     SFAM            4 n( shader )
SGRP            1     SFAM            4 s 3 n( shader 4 )
SGRP            2     SFAM            4 s 3 4 n( shader 4 )
SGRP            3-4   SFAM            4 s 3 8 n( shader 4 )
SGRP            5     SFAM            4 s 3 12 n( shader 4 )
SGRP            6     SFAM            4 s f 3 8 n( shader 4 )
FGRP            1     FFAM            4 s 3 n( plant 4 )
FGRP            2-3   FFAM            4 s 3 12 n( plant 4 )
FGRP            4     FFAM            4 s 3 4 n( plant 4 )
FGRP            5     FFAM            4 s 3 4 n( plant 16 )
FGRP            6     FFAM            4 s 3 8 n( plant 16 )
FGRP            7     FFAM            4 s 3 8 n( plant 20 )
FGRP            8     FFAM            4 s 3 8 n( plant 32 )
RGRP            0     RFAM            4 s 3 n( shader 16 )
RGRP            1     RFAM            4 s 3 4 n( shader 16 )
RGRP            2     RFAM            4 s 3 4 n( shader 28 )
RGRP            3     RFAM            4 s 3 4 n( shader 36 )
RGRP            4     RFAM            4 s 3 4 n( shader 48 )
MFAM            *     DATA            4 s | bitmap
BREC            3-4   DATA            40 shader
BPOL            3     DATA            16 shader
BPOL            4     DATA            20 shader
BPOL            5     DATA            n( 8 ) 20 shader
BPOL            6-7   DATA            n( 8 ) 24 shader
ARIV/DATA       1     DATA            44 shader
ARIV/DATA       2     DATA            52 shader
ARIV/DATA       3     DATA            56 shader
ARIV/DATA       4     DATA            n( 8 ) 40 shader
ARIV/DATA       5-6   DATA            n( 8 ) 44 shader
ARIB/DATA       0     DATA            n( 8 ) 12 shader
ARIB/DATA       1-2   DATA            n( 8 ) 20 shader
ARIB/DATA       3-4   DATA            n( 12 ) 16 shader
ARIB/DATA       5     DATA            n( 12 ) 28 shader
ACRH            *     DATA            12 f
ACRF/DATA       0     PARM            4 f
ACRF/DATA       1     PARM            8 f

ENVI,STAR,DIST,PLAN  *  0000          f
CELE            *     0000            f 4 f
ENVM            *     NSKY,STAR       f
ENVM            *     SUN,SSUN,MOON,SMOO,CELS  f 4 f
WSNP            *     OTNL            n( f )

BTRT/SHTM       *     NAME            f
TXTS            *     INFO            n( f )
TOPS            *     STFP            2 4 f
ETXS            *     INFO            f
ETX1            *     INFO            s n( f )
EISL            *     INFO            6 f
HUE             *     INFO            s f

SNGL            *     NAME            f
CBTM/VARS       *     STRN            4 f
PBSC/VAR        *     STRN            *( 4 f )
CSMV            *     MOVE            1 f
ESDM            *     EMAP            s s f
CPIT            *     FRAM            f
CPO             *     0000            24 f f
CSFO,OUTL       *     0000            24 f
HYPR            *     STG1,STG3       4 f f 4 f
HYPR            *     STG2            12 f
INTR            *     CAM             12 f
INTR            *     PLNT            f
INTR            *     SCEN            f f 4 f
INTR            *     SHDR            *( f )
PLST            *     POBJ            f
PTMP            *     NAME,DEFA       f
PTMP            *     ITMS            *( f )
PTMP            *     ITEM            4 f
PFDT            *     DATA            *( s f )
CMDS            *     NAME            f
ASYN            *     NAME            *( 2 f )
ACST            *     NAME            *( f )
CACH            *     0000            *( f )
APPE,CLIE,PORT,SOUN  *  0000          *( f )
";

/// The forms of object templates: one for each of the client's classes, around that of the class it
/// extends.
const TEMPLATE_FORMS: [&Tag; 29] = [
    b"CCLT", b"RCCT", b"SBMK", b"SBOT", b"SCNC", b"SCOT", b"SDSC", b"SFOT", b"SGLD", b"SGRP",
    b"SHOT", b"SIOT", b"SITN", b"SJED", b"SMLE", b"SMSC", b"SMSD", b"SMSO", b"SPLY", b"SPQO",
    b"SSHP", b"STAT", b"STER", b"STOK", b"STOT", b"SUNI", b"SVOT", b"SWAY", b"SWOT",
];

/// The forms of structures that a parameter of an object template can hold.
const PARAMETER_FORMS: [&Tag; 6] = [b"CSCV", b"CVMM", b"DSSA", b"PCCV", b"RICV", b"SISS"];

/// The form in which an object template names the template that it is based on.
const BASE_FORM: &Tag = b"DERV";

/// Object template parameters that hold the name of a file.
const FILE_PARAMETERS: [&[u8]; 13] = [
    b"animationMapFilename",
    b"appearanceFilename",
    b"arrangementDescriptorFilename",
    b"clientDataFile",
    b"cockpitFilename",
    b"craftedSharedTemplate",
    b"interiorLayoutFileName",
    b"movementDatatable",
    b"palettePathName",
    b"portalLayoutFilename",
    b"slotDescriptorFilename",
    b"structureFootprintFileName",
    b"terrainModificationFileName",
];

/// Object template parameters that hold a string table and a key in it.
const TEXT_PARAMETERS: [&[u8]; 5] = [
    b"detailedDescription",
    b"experiment",
    b"lookAtText",
    b"name",
    b"objectName",
];

type Tag = [u8; 4];

#[derive(Clone, Debug)]
enum Item {
    Skip(usize),
    Text,
    Name(NameKind),
    Counted(Vec<Item>),
    ToEnd(Vec<Item>),
    MayEnd,
}

struct Layout {
    outer: Option<Tag>,
    versions: Option<(u16, u16)>,
    items: Vec<Item>,
}

/// The layouts of [`CHUNKS`] by form and chunk.
static LAYOUTS: LazyLock<HashMap<(Tag, Tag), Vec<Layout>>> = LazyLock::new(|| {
    let mut layouts: HashMap<_, Vec<Layout>> = HashMap::new();
    for line in CHUNKS.lines().filter(|line| !line.is_empty()) {
        let mut words = line.split_whitespace();
        let mut word = || words.next().expect("a chunk layout has four parts");
        let (forms, versions, chunks) = (word(), word(), word());
        let versions = (versions != "*").then(|| {
            let (first, last) = versions.split_once('-').unwrap_or((versions, versions));
            let number = |text: &str| text.parse().expect("a version is a number");
            (number(first), number(last))
        });
        let items = parse_items(&mut words);
        for form in forms.split(',') {
            let (outer, form) = match form.split_once('/') {
                Some((outer, form)) => (Some(tag(outer)), form),
                None => (None, form),
            };
            for chunk in chunks.split(',') {
                let layout = Layout {
                    outer,
                    versions,
                    items: items.clone(),
                };
                layouts
                    .entry((tag(form), tag(chunk)))
                    .or_default()
                    .push(layout);
            }
        }
    }
    layouts
});

fn tag(name: &str) -> Tag {
    let mut tag = *b"    ";
    tag[..name.len()].copy_from_slice(name.as_bytes());
    tag
}

fn parse_items<'a>(words: &mut impl Iterator<Item = &'a str>) -> Vec<Item> {
    let mut items = Vec::new();
    while let Some(word) = words.next() {
        items.push(match word {
            ")" => break,
            "s" => Item::Text,
            "f" => Item::Name(NameKind::File),
            "shader" => Item::Name(NameKind::Shader),
            "plant" => Item::Name(NameKind::TerrainPlant),
            "bitmap" => Item::Name(NameKind::TerrainBitmap),
            "|" => Item::MayEnd,
            "n(" => Item::Counted(parse_items(words)),
            "*(" => Item::ToEnd(parse_items(words)),
            number => Item::Skip(number.parse().expect("a known word of a chunk layout")),
        });
    }
    items
}

/// What a datatable's column holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Column {
    Number,
    Text,
}

/// Where in a file a chunk is.
#[derive(Clone, Debug, Default)]
pub(crate) struct Place {
    /// The forms around it, outermost first, without those that state a version.
    forms: Vec<Tag>,
    /// The version that the closest form around it states.
    version: Option<u16>,
    /// The columns of the datatable that it is in.
    columns: Option<Vec<Column>>,
}

impl Place {
    /// The place of what is in a form of the given type. `chunks` are those directly in it.
    pub(crate) fn within<'a>(
        &self,
        form_type: Tag,
        chunks: impl Iterator<Item = (Tag, &'a [u8])>,
    ) -> Self {
        let mut inner = self.clone();
        match std::str::from_utf8(&form_type).map(str::parse) {
            Ok(Ok(version)) => inner.version = Some(version),
            _ => inner.forms.push(form_type),
        }
        if inner.forms == [*b"DTII"] {
            let mut chunks = chunks.filter(|(tag, _)| tag == b"TYPE");
            inner.columns = chunks
                .next()
                .and_then(|(_, types)| columns(types, inner.version?));
        }
        inner
    }

    /// The form that a chunk here is in, for messages.
    pub(crate) fn form(&self) -> String {
        let form = self.forms.last().copied().unwrap_or_default();
        form.escape_ascii().to_string().trim_end().to_owned()
    }

    /// Lists the names of files in a chunk here, in order. `None` if it is not a chunk in which the
    /// client is known to read any.
    pub(crate) fn names(&self, tag: Tag, data: &[u8]) -> Result<Option<Vec<NameField>>, String> {
        let mut reader = Reader {
            data,
            at: 0,
            names: Vec::new(),
        };
        let layout = self.layout(tag);
        let read = if let Some(layout) = layout {
            reader.items(&layout.items)
        } else if let (b"XXXX", Some(form)) = (&tag, self.template_form()) {
            if form == *BASE_FORM {
                reader.name(NameKind::File)
            } else {
                reader.parameter()
            }
        } else if let (Some(columns), b"ROWS") = (&self.columns, &tag) {
            reader.rows(columns)
        } else {
            return Ok(None);
        };
        let tag = tag.escape_ascii();
        read.map_err(|()| format!("chunk {tag} of {} ends too early", self.form()))?;
        Ok(Some(reader.names))
    }

    /// The closest form, if this is a place in an object template where the client reads
    /// parameters or the name of the base template.
    fn template_form(&self) -> Option<Tag> {
        let (form, around) = self.forms.split_last()?;
        let known = |form: &Tag| TEMPLATE_FORMS.contains(&form) || PARAMETER_FORMS.contains(&form);
        let outermost = self.forms.first()?;
        (TEMPLATE_FORMS.contains(&outermost)
            && around.iter().all(known)
            && (known(form) || form == BASE_FORM))
            .then_some(*form)
    }

    fn layout(&self, tag: Tag) -> Option<&'static Layout> {
        let (form, around) = self.forms.split_last()?;
        LAYOUTS.get(&(*form, tag))?.iter().find(|layout| {
            let version = layout.versions.is_none_or(|(first, last)| {
                self.version
                    .is_some_and(|version| (first..=last).contains(&version))
            });
            version && layout.outer.is_none_or(|outer| around.contains(&outer))
        })
    }
}

/// Reads what a datatable states its columns to be. `None` if the client would not load it.
fn columns(types: &[u8], version: u16) -> Option<Vec<Column>> {
    if version == 0 {
        return types
            .chunks_exact(4)
            .map(|kind| match kind {
                [0 | 1, 0, 0, 0] => Some(Column::Number),
                [2, 0, 0, 0] => Some(Column::Text),
                _ => None,
            })
            .collect();
    }
    types
        .split_inclusive(|&byte| byte == 0)
        .map(|kind| match kind[0].to_ascii_lowercase() {
            b'i' | b'f' | b'h' | b'b' | b'e' | b'v' | b'z' => Some(Column::Number),
            b's' | b'p' => Some(Column::Text),
            _ => None,
        })
        .collect()
}

/// Reads a chunk the way the client does. An error means that the chunk ends too early.
struct Reader<'a> {
    data: &'a [u8],
    at: usize,
    names: Vec<NameField>,
}

impl Reader<'_> {
    fn items(&mut self, items: &[Item]) -> Result<(), ()> {
        for item in items {
            match item {
                Item::Skip(bytes) => self.skip(*bytes)?,
                Item::Text => drop(self.text()?),
                Item::Name(kind) => self.name(*kind)?,
                Item::Counted(items) => {
                    for _ in 0..self.count()? {
                        self.items(items)?;
                    }
                }
                Item::ToEnd(items) => {
                    while self.at < self.data.len() {
                        self.items(items)?;
                    }
                }
                Item::MayEnd if self.at == self.data.len() => return Ok(()),
                Item::MayEnd => {}
            }
        }
        Ok(())
    }

    fn rows(&mut self, columns: &[Column]) -> Result<(), ()> {
        if columns.is_empty() {
            return Ok(());
        }
        for _ in 0..self.count()? {
            for column in columns {
                match column {
                    Column::Number => self.skip(4)?,
                    Column::Text => self.name(NameKind::File)?,
                }
            }
        }
        Ok(())
    }

    /// Reads a parameter of an object template: its name, and a value that states its own form.
    fn parameter(&mut self) -> Result<(), ()> {
        // A list's elements have a chunk each, without a name.
        let Ok(name) = self.text() else {
            return Ok(());
        };
        let name = &self.data[name];
        if FILE_PARAMETERS.contains(&name) {
            self.value(&|reader| reader.name(NameKind::File))
        } else if TEXT_PARAMETERS.contains(&name) {
            self.value(&|reader| {
                reader.value(&|reader| reader.name(NameKind::StringTable))?;
                reader.value(&|reader| reader.text().map(drop))
            })
        } else {
            Ok(())
        }
    }

    /// Reads a parameter's value: nothing, one, or a choice of several with a weight each.
    fn value(&mut self, single: &dyn Fn(&mut Self) -> Result<(), ()>) -> Result<(), ()> {
        const SINGLE: u8 = 1;
        const WEIGHTED_LIST: u8 = 2;
        let kind = *self.data.get(self.at).ok_or(())?;
        self.at += 1;
        match kind {
            SINGLE => single(self),
            WEIGHTED_LIST => {
                for _ in 0..self.count()? {
                    self.skip(4)?;
                    self.value(single)?;
                }
                Ok(())
            }
            _ => Ok(()),
        }
    }

    fn skip(&mut self, bytes: usize) -> Result<(), ()> {
        if self.data.len() - self.at < bytes {
            return Err(());
        }
        self.at += bytes;
        Ok(())
    }

    fn count(&mut self) -> Result<u32, ()> {
        let start = self.at;
        self.skip(4)?;
        let bytes = self.data[start..self.at].try_into().expect("four bytes");
        // The client reads a signed number, and nothing if it is negative.
        Ok(i32::from_le_bytes(bytes).max(0).unsigned_abs())
    }

    fn text(&mut self) -> Result<Range<usize>, ()> {
        let rest = &self.data[self.at..];
        let length = rest.iter().position(|&byte| byte == 0).ok_or(())?;
        let text = self.at..self.at + length;
        self.at = text.end + 1;
        Ok(text)
    }

    fn name(&mut self, kind: NameKind) -> Result<(), ()> {
        let range = self.text()?;
        if !range.is_empty() {
            self.names.push(NameField { range, kind });
        }
        Ok(())
    }
}
