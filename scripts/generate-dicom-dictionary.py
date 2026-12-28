#!/usr/bin/env python3
"""Generate the implicit-VR lookup from a pinned DICOM PS3.6 DocBook file."""

import argparse
import difflib
import hashlib
import re
import sys
import xml.etree.ElementTree as ET
from pathlib import Path


EDITION = "2026e"
SOURCE_SHA256 = "d0cad1e17e0ba90c56245cc353854be65139ebc2a27761544077d4c3024b5fb3"
MAX_SOURCE_BYTES = 16 * 1024 * 1024
TABLE_ROWS = {"table_6-1": 5269, "table_7-1": 22, "table_8-1": 19}
UID_TABLE_ROWS = 468
VRS = {
    "AE",
    "AS",
    "AT",
    "CS",
    "DA",
    "DS",
    "DT",
    "FD",
    "FL",
    "IS",
    "LO",
    "LT",
    "OB",
    "OD",
    "OF",
    "OL",
    "OV",
    "OW",
    "PN",
    "SH",
    "SL",
    "SQ",
    "SS",
    "ST",
    "SV",
    "TM",
    "UC",
    "UI",
    "UL",
    "UN",
    "UR",
    "US",
    "UT",
    "UV",
}
NO_VR_TAGS = {
    "00080202": "",
    "00189445": "",
    "00280020": "",
    "300A0135": "",
    "FFFEE000": "See Note",
    "FFFEE00D": "See Note",
    "FFFEE0DD": "See Note",
}
TAG = re.compile(r"\(([0-9A-Fx]{4}),([0-9A-Fx]{4})\)\Z")
UID = re.compile(r"(?:0|[1-9][0-9]*)(?:\.(?:0|[1-9][0-9]*))+\Z")
XML_ID = "{http://www.w3.org/XML/1998/namespace}id"
OUTPUT = Path(__file__).resolve().parents[1] / "wsi-dicom-core" / "src" / "dictionary.rs"
TAG_CONSTANTS = """
ACCESSION_NUMBER ACQUISITION_CONTEXT_SEQUENCE ACQUISITION_DATE ACQUISITION_DATE_TIME ACQUISITION_TIME ACQUISITION_UID ADMITTING_DIAGNOSES_DESCRIPTION ALGORITHM_FAMILY_CODE_SEQUENCE ALGORITHM_NAME ALGORITHM_NAME_CODE_SEQUENCE ALGORITHM_PARAMETERS ALGORITHM_SOURCE ALGORITHM_VERSION ALTERNATE_CONTENT_DESCRIPTION_SEQUENCE ANATOMIC_REGION_MODIFIER_SEQUENCE ANATOMIC_REGION_SEQUENCE ANATOMICAL_ORIENTATION_TYPE ANNOTATION_APPLIES_TO_ALL_OPTICAL_PATHS ANNOTATION_APPLIES_TO_ALL_Z_PLANES ANNOTATION_COORDINATE_TYPE ANNOTATION_GROUP_ALGORITHM_IDENTIFICATION_SEQUENCE ANNOTATION_GROUP_DESCRIPTION ANNOTATION_GROUP_GENERATION_TYPE ANNOTATION_GROUP_LABEL ANNOTATION_GROUP_NUMBER ANNOTATION_GROUP_SEQUENCE ANNOTATION_GROUP_UID ANNOTATION_INDEX_LIST ANNOTATION_PROPERTY_CATEGORY_CODE_SEQUENCE ANNOTATION_PROPERTY_TYPE_CODE_SEQUENCE ANNOTATION_PROPERTY_TYPE_MODIFIER_CODE_SEQUENCE ATTRIBUTE_MODIFICATION_DATE_TIME AVAILABLE_TRANSFER_SYNTAX_UID BARCODE_VALUE BITS_ALLOCATED BITS_STORED BLENDING_LOOKUP_TABLE_DATA BLOCK_IDENTIFYING_INFORMATION_STATUS BLUE_PALETTE_COLOR_LOOKUP_TABLE_DATA BLUE_PALETTE_COLOR_LOOKUP_TABLE_DESCRIPTOR BODY_PART_EXAMINED BULK_MOTION_COMPENSATION_TECHNIQUE BURNED_IN_ANNOTATION CARDIAC_SYNCHRONIZATION_TECHNIQUE CELL_VALUES_SEQUENCE CERTIFICATE_OF_SIGNER CERTIFICATE_TYPE CERTIFIED_TIMESTAMP CERTIFIED_TIMESTAMP_TYPE CHANNEL_DEFINITION_SEQUENCE CHANNEL_MAXIMUM_VALUE CHANNEL_MINIMUM_VALUE CINE_RATE CLINICAL_TRIAL_PROTOCOL_ETHICS_COMMITTEE_APPROVAL_NUMBER CLINICAL_TRIAL_SUBJECT_ID CLINICAL_TRIAL_SUBJECT_READING_ID CODE_MEANING CODE_VALUE CODING_SCHEME_DESIGNATOR CODING_SCHEME_REGISTRY CODING_SCHEME_UID CODING_SCHEME_VERSION COLOR_SPACE COLUMN_POSITION_IN_TOTAL_IMAGE_PIXEL_MATRIX COLUMNS COMMON_Z_COORDINATE_VALUE COMPLETION_FLAG CONCATENATION_FRAME_OFFSET_NUMBER CONCATENATION_UID CONCEPT_CODE_SEQUENCE CONCEPT_NAME_CODE_SEQUENCE CONCEPTUAL_VOLUME_CONSTITUENT_INDEX CONCEPTUAL_VOLUME_IDENTIFICATION_SEQUENCE CONSENT_FOR_DISTRIBUTION_FLAG CONSULTING_PHYSICIAN_IDENTIFICATION_SEQUENCE CONSULTING_PHYSICIAN_NAME CONTAINER_IDENTIFIER CONTAINER_TYPE_CODE_SEQUENCE CONTENT_CREATOR_NAME CONTENT_DATE CONTENT_DESCRIPTION CONTENT_LABEL CONTENT_QUALIFICATION CONTENT_SEQUENCE CONTENT_TEMPLATE_SEQUENCE CONTENT_TIME CONTEXT_GROUP_EXTENSION_CREATOR_UID CONTEXT_GROUP_EXTENSION_FLAG CONTEXT_GROUP_IDENTIFICATION_SEQUENCE CONTEXT_GROUP_LOCAL_VERSION CONTEXT_GROUP_VERSION CONTEXT_IDENTIFIER CONTEXT_UID CONTINUITY_OF_CONTENT CONTRAST_BOLUS_ADMINISTRATION_ROUTE_SEQUENCE CONTRAST_BOLUS_AGENT_NUMBER CONTRAST_BOLUS_AGENT_SEQUENCE CONTRIBUTING_EQUIPMENT_SEQUENCE CONTRIBUTION_DESCRIPTION CONVERSION_SOURCE_ATTRIBUTES_SEQUENCE CONVERSION_TYPE CURRENT_REQUESTED_PROCEDURE_EVIDENCE_SEQUENCE DATA_ELEMENTS_SIGNED DATA_SET_TRAILING_PADDING DATE DATE_OF_LAST_CALIBRATION DATE_TIME DATETIME DEIDENTIFICATION_ACTION DEIDENTIFICATION_ACTION_SEQUENCE DEIDENTIFICATION_METHOD DEIDENTIFICATION_METHOD_CODE_SEQUENCE DERIVATION_CODE_SEQUENCE DERIVATION_CONCEPTUAL_VOLUME_SEQUENCE DERIVATION_IMAGE_SEQUENCE DEVICE_DIAMETER DEVICE_SERIAL_NUMBER DEVICE_UID DICOM_MEDIA_RETRIEVAL_SEQUENCE DICOM_RETRIEVAL_SEQUENCE DIGITAL_SIGNATURE_DATE_TIME DIGITAL_SIGNATURE_PURPOSE_CODE_SEQUENCE DIGITAL_SIGNATURE_UID DIGITAL_SIGNATURES_SEQUENCE DIMENSION_DESCRIPTION_LABEL DIMENSION_INDEX_POINTER DIMENSION_INDEX_PRIVATE_CREATOR DIMENSION_INDEX_SEQUENCE DIMENSION_INDEX_VALUES DIMENSION_ORGANIZATION_SEQUENCE DIMENSION_ORGANIZATION_TYPE DIMENSION_ORGANIZATION_UID DIRECTORY_RECORD_SEQUENCE DIRECTORY_RECORD_TYPE DISTANCE_BETWEEN_FOCAL_PLANES DISTRIBUTION_TYPE DOUBLE_FLOAT_PIXEL_DATA DOUBLE_FLOAT_PIXEL_PADDING_RANGE_LIMIT DOUBLE_FLOAT_PIXEL_PADDING_VALUE DOUBLE_FLOAT_REAL_WORLD_VALUE_FIRST_VALUE_MAPPED DOUBLE_FLOAT_REAL_WORLD_VALUE_LAST_VALUE_MAPPED DOUBLE_POINT_COORDINATES_DATA ENCRYPTED_ATTRIBUTES_SEQUENCE ENCRYPTED_CONTENT ENCRYPTED_CONTENT_TRANSFER_SYNTAX_UID ENDING_RESPIRATORY_AMPLITUDE EQUIVALENT_CODE_SEQUENCE EXTENDED_CODE_MEANING EXTENDED_CODE_VALUE EXTENDED_DEPTH_OF_FIELD EXTENDED_MATCHING_MECHANISMS EXTENDED_OFFSET_TABLE EXTENDED_OFFSET_TABLE_LENGTHS FAILED_SOP_SEQUENCE FAILURE_REASON FILE_META_INFORMATION_GROUP_LENGTH FILE_META_INFORMATION_VERSION FILE_SET_CONSISTENCY_FLAG FILE_SET_DESCRIPTOR_FILE_ID FILE_SET_ID FILLER_ORDER_NUMBER_IMAGING_SERVICE_REQUEST FLOAT_PIXEL_DATA FLOAT_PIXEL_PADDING_RANGE_LIMIT FLOAT_PIXEL_PADDING_VALUE FLOATING_POINT_VALUE FLOATING_POINT_VALUES FOCUS_METHOD FRAME_ACQUISITION_DATE_TIME FRAME_ANATOMY_SEQUENCE FRAME_CONTENT_SEQUENCE FRAME_EXTRACTION_SEQUENCE FRAME_LATERALITY FRAME_OF_REFERENCE_UID FRAME_TIME FRAME_TIME_VECTOR FRAME_TYPE FRAME_VOILUT_SEQUENCE FUNCTIONAL_GROUP_POINTER FUNCTIONAL_GROUP_PRIVATE_CREATOR FUNCTIONAL_MR_SEQUENCE GRAPHIC_DATA GRAPHIC_TYPE GREEN_PALETTE_COLOR_LOOKUP_TABLE_DATA GREEN_PALETTE_COLOR_LOOKUP_TABLE_DESCRIPTOR GROUP_OF_PATIENTS_IDENTIFICATION_SEQUENCE HIGH_BIT HL7_STRUCTURED_DOCUMENT_REFERENCE_SEQUENCE ICC_PROFILE ICON_IMAGE_SEQUENCE IDENTICAL_DOCUMENTS_SEQUENCE IDENTIFYING_PRIVATE_ELEMENTS ILLUMINATION_COLOR_CODE_SEQUENCE ILLUMINATION_TYPE_CODE_SEQUENCE ILLUMINATION_WAVE_LENGTH IMAGE_LATERALITY IMAGE_ORIENTATION_PATIENT IMAGE_ORIENTATION_SLIDE IMAGE_POSITION_PATIENT IMAGE_TYPE IMAGED_VOLUME_DEPTH IMAGED_VOLUME_HEIGHT IMAGED_VOLUME_WIDTH IMAGER_PIXEL_SPACING IMPLEMENTATION_CLASS_UID IMPLEMENTATION_VERSION_NAME IN_CONCATENATION_NUMBER IN_CONCATENATION_TOTAL_NUMBER INSTANCE_CREATION_DATE INSTANCE_CREATION_TIME INSTANCE_CREATOR_UID INSTANCE_NUMBER INSTITUTION_CODE_SEQUENCE INSTITUTION_NAME INTERVALS_ACQUIRED IRRADIATION_EVENT_UID ISSUER_OF_ACCESSION_NUMBER_SEQUENCE ISSUER_OF_PATIENT_ID ISSUER_OF_THE_CONTAINER_IDENTIFIER_SEQUENCE ISSUER_OF_THE_SPECIMEN_IDENTIFIER_SEQUENCE LABEL_TEXT LANGUAGE_CODE_SEQUENCE LATERALITY LOCAL_NAMESPACE_ENTITY_ID LONG_CODE_VALUE LONG_PRIMITIVE_POINT_INDEX_LIST LONGITUDINAL_TEMPORAL_INFORMATION_MODIFIED LONGITUDINAL_TEMPORAL_OFFSET_FROM_EVENT LOSSY_IMAGE_COMPRESSION LOSSY_IMAGE_COMPRESSION_METHOD LOSSY_IMAGE_COMPRESSION_RATIO LUT_DATA LUT_DESCRIPTOR LUT_EXPLANATION LUT_LABEL MAC_ALGORITHM MAC_CALCULATION_TRANSFER_SYNTAX_UID MAC_PARAMETERS_SEQUENCE MACID_NUMBER MANUFACTURER MANUFACTURER_MODEL_NAME MAPPING_RESOURCE MAPPING_RESOURCE_IDENTIFICATION_SEQUENCE MAPPING_RESOURCE_UID MAXIMUM_FRACTIONAL_VALUE MEASURED_VALUE_SEQUENCE MEASUREMENT_LATERALITY MEASUREMENT_UNITS_CODE_SEQUENCE MEASUREMENT_VALUES_SEQUENCE MEASUREMENTS_SEQUENCE MEDIA_STORAGE_SOP_CLASS_UID MEDIA_STORAGE_SOP_INSTANCE_UID MODALITIES_IN_STUDY MODALITY MODIFIED_ATTRIBUTES_SEQUENCE MODIFYING_SYSTEM MULTI_FRAME_SOURCE_SOP_INSTANCE_UID NAME_OF_PHYSICIANS_READING_STUDY NOMINAL_PERCENTAGE_OF_CARDIAC_PHASE NOMINAL_PERCENTAGE_OF_RESPIRATORY_PHASE NOMINAL_SCANNED_PIXEL_SPACING NONCONFORMING_MODIFIED_ATTRIBUTES_SEQUENCE NONIDENTIFYING_PRIVATE_ELEMENTS NTP_SOURCE_ADDRESS NUMBER_OF_ANNOTATIONS NUMBER_OF_FOCAL_PLANES NUMBER_OF_FRAMES NUMBER_OF_OPTICAL_PATHS NUMBER_OF_SERIES_RELATED_INSTANCES NUMBER_OF_STUDY_RELATED_INSTANCES NUMBER_OF_STUDY_RELATED_SERIES NUMBER_OF_TABLE_COLUMNS NUMBER_OF_TABLE_ROWS NUMERIC_VALUE NUMERIC_VALUE_QUALIFIER_CODE_SEQUENCE OBJECTIVE_LENS_POWER OBSERVER_TYPE OFFSET_OF_REFERENCED_LOWER_LEVEL_DIRECTORY_ENTITY OFFSET_OF_THE_FIRST_DIRECTORY_RECORD_OF_THE_ROOT_DIRECTORY_ENTITY OFFSET_OF_THE_LAST_DIRECTORY_RECORD_OF_THE_ROOT_DIRECTORY_ENTITY OFFSET_OF_THE_NEXT_DIRECTORY_RECORD OPERATOR_IDENTIFICATION_SEQUENCE OPERATORS_NAME OPHTHALMIC_VOLUMETRIC_PROPERTIES_FLAG OPTICAL_PATH_DESCRIPTION OPTICAL_PATH_IDENTIFICATION_SEQUENCE OPTICAL_PATH_IDENTIFIER OPTICAL_PATH_SEQUENCE ORDER_FILLER_IDENTIFIER_SEQUENCE ORDER_PLACER_IDENTIFIER_SEQUENCE ORIGINAL_ATTRIBUTES_SEQUENCE OTHER_FAILURES_SEQUENCE OTHER_PATIENT_I_DS_SEQUENCE PALETTE_COLOR_LOOKUP_TABLE_SEQUENCE PALETTE_COLOR_LOOKUP_TABLE_UID PARAMETRIC_MAP_FRAME_TYPE_SEQUENCE PARTICIPANT_SEQUENCE PARTICIPATION_DATE_TIME PARTICIPATION_TYPE PATIENT_AGE PATIENT_BIRTH_DATE PATIENT_BIRTH_DATE_IN_ALTERNATIVE_CALENDAR PATIENT_BIRTH_TIME PATIENT_BREED_CODE_SEQUENCE PATIENT_BREED_DESCRIPTION PATIENT_COMMENTS PATIENT_DEATH_DATE_IN_ALTERNATIVE_CALENDAR PATIENT_ID PATIENT_IDENTITY_REMOVED PATIENT_NAME PATIENT_ORIENTATION PATIENT_ORIENTATION_CODE_SEQUENCE PATIENT_SEX PATIENT_SIZE PATIENT_SPECIES_CODE_SEQUENCE PATIENT_SPECIES_DESCRIPTION PATIENT_WEIGHT PER_FRAME_FUNCTIONAL_GROUPS_SEQUENCE PERFORMED_PROCEDURE_CODE_SEQUENCE PERFORMED_PROCEDURE_STEP_START_DATE PERFORMED_PROCEDURE_STEP_START_TIME PERFORMING_PHYSICIAN_IDENTIFICATION_SEQUENCE PERFORMING_PHYSICIAN_NAME PERSON_IDENTIFICATION_CODE_SEQUENCE PERSON_NAME PERTINENT_OTHER_EVIDENCE_SEQUENCE PHOTOMETRIC_INTERPRETATION PHYSICIANS_OF_RECORD PHYSICIANS_OF_RECORD_IDENTIFICATION_SEQUENCE PHYSICIANS_READING_STUDY_IDENTIFICATION_SEQUENCE PIXEL_ASPECT_RATIO PIXEL_DATA PIXEL_DATA_PROVIDER_URL PIXEL_MEASURES_SEQUENCE PIXEL_ORIGIN_INTERPRETATION PIXEL_PADDING_RANGE_LIMIT PIXEL_PADDING_VALUE PIXEL_PRESENTATION PIXEL_REPRESENTATION PIXEL_SPACING PIXEL_VALUE_TRANSFORMATION_SEQUENCE PLACER_ORDER_NUMBER_IMAGING_SERVICE_REQUEST PLANAR_CONFIGURATION PLANE_ORIENTATION_SEQUENCE PLANE_POSITION_SEQUENCE PLANE_POSITION_SLIDE_SEQUENCE POINT_COORDINATES_DATA POSITION_REFERENCE_INDICATOR PREDECESSOR_DOCUMENTS_SEQUENCE PRELIMINARY_FLAG PRESENTATION_LUT_SHAPE PRIMARY_ANATOMIC_STRUCTURE_MODIFIER_SEQUENCE PRIMARY_ANATOMIC_STRUCTURE_SEQUENCE PRIVATE_CREATOR_REFERENCE PRIVATE_DATA_ELEMENT_CHARACTERISTICS_SEQUENCE PRIVATE_DATA_ELEMENT_DEFINITION_SEQUENCE PRIVATE_DATA_ELEMENT_NUMBER_OF_ITEMS PRIVATE_DATA_ELEMENT_VALUE_MULTIPLICITY PRIVATE_DATA_ELEMENT_VALUE_REPRESENTATION PRIVATE_GROUP_REFERENCE PRIVATE_INFORMATION_CREATOR_UID PURPOSE_OF_REFERENCE_CODE_SEQUENCE PYRAMID_LABEL PYRAMID_UID QUALITY_CONTROL_IMAGE QUANTITY_DEFINITION_SEQUENCE RATIONAL_DENOMINATOR_VALUE RATIONAL_NUMERATOR_VALUE REAL_WORLD_VALUE_FIRST_VALUE_MAPPED REAL_WORLD_VALUE_INTERCEPT REAL_WORLD_VALUE_LAST_VALUE_MAPPED REAL_WORLD_VALUE_LUT_DATA REAL_WORLD_VALUE_MAPPING_SEQUENCE REAL_WORLD_VALUE_SLOPE REASON_FOR_THE_ATTRIBUTE_MODIFICATION RECEIVING_PRESENTATION_ADDRESS RECOGNIZABLE_VISUAL_FEATURES RECOMMENDED_ABSENT_PIXEL_CIE_LAB_VALUE RECOMMENDED_DISPLAY_CIE_LAB_VALUE RECORD_IN_USE_FLAG RED_PALETTE_COLOR_LOOKUP_TABLE_DATA RED_PALETTE_COLOR_LOOKUP_TABLE_DESCRIPTOR REFERENCED_CONTENT_ITEM_IDENTIFIER REFERENCED_DATE_TIME REFERENCED_DIGITAL_SIGNATURE_SEQUENCE REFERENCED_FILE_ID REFERENCED_FRAME_NUMBER REFERENCED_FRAME_OF_REFERENCE_UID REFERENCED_IMAGE_SEQUENCE REFERENCED_INSTANCE_SEQUENCE REFERENCED_OPTICAL_PATH_IDENTIFIER REFERENCED_PATIENT_PHOTO_SEQUENCE REFERENCED_PERFORMED_PROCEDURE_STEP_SEQUENCE REFERENCED_REAL_WORLD_VALUE_MAPPING_INSTANCE_SEQUENCE REFERENCED_SAMPLE_POSITIONS REFERENCED_SEGMENT_NUMBER REFERENCED_SERIES_SEQUENCE REFERENCED_SOP_CLASS_UID REFERENCED_SOP_CLASS_UID_IN_FILE REFERENCED_SOP_INSTANCE_MAC_SEQUENCE REFERENCED_SOP_INSTANCE_UID REFERENCED_SOP_INSTANCE_UID_IN_FILE REFERENCED_SOP_SEQUENCE REFERENCED_TIME_OFFSETS REFERENCED_TRANSFER_SYNTAX_UID_IN_FILE REFERENCED_WAVEFORM_CHANNELS REFERRING_PHYSICIAN_IDENTIFICATION_SEQUENCE REFERRING_PHYSICIAN_NAME RELATIONSHIP_TYPE REPRESENTATIVE_FRAME_NUMBER REQUEST_ATTRIBUTES_SEQUENCE REQUESTED_PROCEDURE_ID RESCALE_INTERCEPT RESCALE_SLOPE RESCALE_TYPE RESPIRATORY_MOTION_COMPENSATION_TECHNIQUE RESPIRATORY_TRIGGER_TYPE RESPONSIBLE_PERSON RETRIEVE_URL ROW_POSITION_IN_TOTAL_IMAGE_PIXEL_MATRIX ROWS SAMPLES_PER_PIXEL SCHEDULED_PROCEDURE_STEP_ID SEGMENT_ALGORITHM_NAME SEGMENT_ALGORITHM_TYPE SEGMENT_DESCRIPTION SEGMENT_IDENTIFICATION_SEQUENCE SEGMENT_LABEL SEGMENT_NUMBER SEGMENT_SEQUENCE SEGMENTATION_ALGORITHM_IDENTIFICATION_SEQUENCE SEGMENTATION_FRACTIONAL_TYPE SEGMENTATION_TYPE SEGMENTED_BLUE_PALETTE_COLOR_LOOKUP_TABLE_DATA SEGMENTED_GREEN_PALETTE_COLOR_LOOKUP_TABLE_DATA SEGMENTED_PROPERTY_CATEGORY_CODE_SEQUENCE SEGMENTED_PROPERTY_TYPE_CODE_SEQUENCE SEGMENTED_PROPERTY_TYPE_MODIFIER_CODE_SEQUENCE SEGMENTED_RED_PALETTE_COLOR_LOOKUP_TABLE_DATA SEGMENTS_OVERLAP SELECTOR_ATTRIBUTE SELECTOR_ATTRIBUTE_VR SELECTOR_DS_VALUE SELECTOR_DT_VALUE SELECTOR_FD_VALUE SELECTOR_FL_VALUE SELECTOR_IS_VALUE SELECTOR_SEQUENCE_POINTER SELECTOR_SEQUENCE_POINTER_ITEMS SELECTOR_SEQUENCE_POINTER_PRIVATE_CREATOR SELECTOR_SL_VALUE SELECTOR_SS_VALUE SELECTOR_SV_VALUE SELECTOR_UC_VALUE SELECTOR_UL_VALUE SELECTOR_US_VALUE SELECTOR_UV_VALUE SELECTOR_VALUE_NUMBER SENDING_PRESENTATION_ADDRESS SERIES_DATE SERIES_DESCRIPTION SERIES_INSTANCE_UID SERIES_NUMBER SERIES_TIME SEX_PARAMETERS_FOR_CLINICAL_USE_CATEGORY_CODE_SEQUENCE SHARED_FUNCTIONAL_GROUPS_SEQUENCE SIGNATURE SIMPLE_FRAME_LIST SLICE_THICKNESS SMALLEST_IMAGE_PIXEL_VALUE SOFTWARE_VERSIONS SOP_CLASS_UID SOP_INSTANCE_UID SOP_INSTANCE_UID_OF_CONCATENATION_SOURCE SOURCE_ACQUISITION_PROTOCOL_ELEMENT_NUMBER SOURCE_APPLICATION_ENTITY_TITLE SOURCE_CONCEPTUAL_VOLUME_SEQUENCE SOURCE_IMAGE_SEQUENCE SOURCE_INSTANCE_SEQUENCE SOURCE_PRESENTATION_ADDRESS SOURCE_RECONSTRUCTION_PROTOCOL_ELEMENT_NUMBER SPACING_BETWEEN_SLICES SPATIAL_LOCATIONS_PRESERVED SPECIFIC_CHARACTER_SET SPECIMEN_DESCRIPTION_SEQUENCE SPECIMEN_DETAILED_DESCRIPTION SPECIMEN_IDENTIFIER SPECIMEN_LABEL_IN_IMAGE SPECIMEN_LOCALIZATION_CONTENT_ITEM_SEQUENCE SPECIMEN_PREPARATION_SEQUENCE SPECIMEN_PREPARATION_STEP_CONTENT_ITEM_SEQUENCE SPECIMEN_REFERENCE_SEQUENCE SPECIMEN_SHORT_DESCRIPTION SPECIMEN_TYPE_CODE_SEQUENCE SPECIMEN_UID STACK_ID STARTING_RESPIRATORY_AMPLITUDE STEREO_PAIRS_PRESENT STRAIN_DESCRIPTION STUDIES_CONTAINING_OTHER_REFERENCED_INSTANCES_SEQUENCE STUDY_DATE STUDY_DESCRIPTION STUDY_ID STUDY_INSTANCE_UID STUDY_TIME SUBJECT_RELATIVE_POSITION_IN_IMAGE SYNCHRONIZATION_FRAME_OF_REFERENCE_UID TABLE_COLUMN_DEFINITION_SEQUENCE TABLE_COLUMN_NUMBER TABLE_ROW_DEFINITION_SEQUENCE TABLE_ROW_NUMBER TABULATED_VALUES_SEQUENCE TEMPLATE_IDENTIFIER TEMPORAL_RANGE_TYPE TEXT_VALUE TILES_OVERLAP TIME TIME_OF_LAST_CALIBRATION TIMEZONE_OFFSET_FROM_UTC TOTAL_PIXEL_MATRIX_COLUMNS TOTAL_PIXEL_MATRIX_FOCAL_PLANES TOTAL_PIXEL_MATRIX_ORIGIN_SEQUENCE TOTAL_PIXEL_MATRIX_ROWS TRACK_POINT_INDEX_LIST TRACKING_ID TRACKING_UID TRANSFER_SYNTAX_UID TYPE_OF_INSTANCES TYPE_OF_PATIENT_ID UID UNASSIGNED_PER_FRAME_CONVERTED_ATTRIBUTES_SEQUENCE UNASSIGNED_SHARED_CONVERTED_ATTRIBUTES_SEQUENCE UNIVERSAL_ENTITY_ID UNIVERSAL_ENTITY_ID_TYPE URN_CODE_VALUE VALUE_TYPE VERIFICATION_DATE_TIME VERIFICATION_FLAG VERIFYING_OBSERVER_IDENTIFICATION_CODE_SEQUENCE VERIFYING_OBSERVER_NAME VERIFYING_OBSERVER_SEQUENCE VERIFYING_ORGANIZATION VOILUT_FUNCTION VOILUT_SEQUENCE VOLUME_BASED_CALCULATION_TECHNIQUE VOLUMETRIC_PROPERTIES WADO_RETRIEVAL_SEQUENCE WADORS_RETRIEVAL_SEQUENCE WARNING_REASON WAVEFORM_BITS_ALLOCATED WAVEFORM_DATA WAVEFORM_PADDING_VALUE WAVEFORM_SEQUENCE WHOLE_SLIDE_MICROSCOPY_IMAGE_FRAME_TYPE_SEQUENCE WINDOW_CENTER WINDOW_CENTER_WIDTH_EXPLANATION WINDOW_WIDTH X_OFFSET_IN_SLIDE_COORDINATE_SYSTEM XDS_RETRIEVAL_SEQUENCE Y_OFFSET_IN_SLIDE_COORDINATE_SYSTEM Z_OFFSET_IN_SLIDE_COORDINATE_SYSTEM
""".split()
# `DATETIME` is the TIFF tag name; DICOM exposes the distinct `DATE_TIME` keyword.
TAG_CONSTANTS.remove("DATETIME")
UID_CONSTANTS = """
BASIC_TEXT_SR_STORAGE COMPREHENSIVE_SR_STORAGE COMPREHENSIVE3_DSR_STORAGE CT_IMAGE_STORAGE DEFLATED_EXPLICIT_VR_LITTLE_ENDIAN DEFLATED_IMAGE_FRAME_COMPRESSION ENCAPSULATED_UNCOMPRESSED_EXPLICIT_VR_LITTLE_ENDIAN ENHANCED_CONTINUOUS_RT_IMAGE_STORAGE ENHANCED_CT_IMAGE_STORAGE ENHANCED_MR_COLOR_IMAGE_STORAGE ENHANCED_MR_IMAGE_STORAGE ENHANCED_PET_IMAGE_STORAGE ENHANCED_RT_IMAGE_STORAGE ENHANCED_SR_STORAGE EXPLICIT_VR_BIG_ENDIAN EXPLICIT_VR_LITTLE_ENDIAN HEVCM10P51 HEVCMP51 HTJ2K HTJ2K_LOSSLESS HTJ2K_LOSSLESS_RPCL IMPLICIT_VR_LITTLE_ENDIAN JPEG_BASELINE8_BIT JPEG_EXTENDED12_BIT JPEG_FULL_PROGRESSION_NON_HIERARCHICAL1012 JPEG_LOSSLESS JPEG_LOSSLESS_SV1 JPEG_SPECTRAL_SELECTION_NON_HIERARCHICAL68 JPEG2000 JPEG2000_LOSSLESS JPEG2000MC JPEG2000MC_LOSSLESS JPEGLS_LOSSLESS JPEGLS_NEAR_LOSSLESS JPEGXL JPEGXL_LOSSLESS JPEGXLJPEG_RECOMPRESSION JPIP_REFERENCED JPIP_REFERENCED_DEFLATE JPIPHTJ2K_REFERENCED JPIPHTJ2K_REFERENCED_DEFLATE KEY_OBJECT_SELECTION_DOCUMENT_STORAGE LABEL_MAP_SEGMENTATION_STORAGE LEGACY_CONVERTED_ENHANCED_CT_IMAGE_STORAGE LEGACY_CONVERTED_ENHANCED_MR_IMAGE_STORAGE LEGACY_CONVERTED_ENHANCED_PET_IMAGE_STORAGE MICROSCOPY_BULK_SIMPLE_ANNOTATIONS_STORAGE MPEG2MPHL MPEG2MPHLF MPEG2MPML MPEG2MPMLF MPEG4HP41 MPEG4HP41BD MPEG4HP41BDF MPEG4HP41F MPEG4HP422D MPEG4HP422DF MPEG4HP423D MPEG4HP423DF MPEG4HP42STEREO MPEG4HP42STEREOF MR_IMAGE_STORAGE MR_SPECTROSCOPY_STORAGE OPHTHALMIC_OPTICAL_COHERENCE_TOMOGRAPHY_BSCAN_VOLUME_ANALYSIS_STORAGE OPHTHALMIC_TOMOGRAPHY_IMAGE_STORAGE PARAMETRIC_MAP_STORAGE PHOTOACOUSTIC_IMAGE_STORAGE RLE_LOSSLESS RT_STRUCTURE_SET_STORAGE SEGMENTATION_STORAGE SMPTEST211020_UNCOMPRESSED_PROGRESSIVE_ACTIVE_VIDEO VL_WHOLE_SLIDE_MICROSCOPY_IMAGE_STORAGE
""".split()


class GenerationError(Exception):
    pass


def text(element):
    return " ".join("".join(element.itertext()).split())


def identifier_text(element):
    return text(element).replace("\u200b", "").replace("\u00ad", "")


def load_source(path):
    if not path.is_file():
        raise GenerationError(f"missing source {path}")
    if path.stat().st_size > MAX_SOURCE_BYTES:
        raise GenerationError(f"{path} exceeds {MAX_SOURCE_BYTES} bytes")
    source = path.read_bytes()
    actual = hashlib.sha256(source).hexdigest()
    if actual != SOURCE_SHA256:
        raise GenerationError(
            f"{path} has SHA-256 {actual}, expected DICOM {EDITION} digest {SOURCE_SHA256}"
        )
    try:
        root = ET.fromstring(source)
    except ET.ParseError as error:
        raise GenerationError(f"cannot parse {path}: {error}") from error
    namespace = root.tag.partition("}")[0] + "}"
    if root.tag != f"{namespace}book" or root.get("label") != "PS3.6":
        raise GenerationError("source is not the PS3.6 DocBook")
    subtitle = root.find(f"{namespace}subtitle")
    if subtitle is None or text(subtitle) != f"DICOM PS3.6 {EDITION} - Data Dictionary":
        raise GenerationError(f"source does not identify DICOM PS3.6 {EDITION}")
    return root, namespace


def parse_vrs(tag, value):
    if tag in NO_VR_TAGS:
        if value != NO_VR_TAGS[tag]:
            raise GenerationError(f"{tag} has unexpected VR {value!r}")
        return ()
    if not value:
        raise GenerationError(f"{tag} has no VR")
    vrs = tuple(value.split(" or "))
    unknown = [vr for vr in vrs if vr not in VRS]
    if unknown:
        raise GenerationError(f"{tag} has unknown VR expression {value!r}")
    if len(set(vrs)) != len(vrs):
        raise GenerationError(f"{tag} repeats a VR in {value!r}")
    return vrs


def parse_dictionary_rows(root, namespace):
    parsed = []
    seen = set()
    for table_id, expected_rows in TABLE_ROWS.items():
        table = root.find(f".//{namespace}table[@{XML_ID}='{table_id}']")
        if table is None:
            raise GenerationError(f"missing {table_id}")
        headers = [
            text(cell)
            for cell in table.findall(
                f"./{namespace}thead/{namespace}tr/{namespace}th"
            )
        ]
        if headers != ["Tag", "Name", "Keyword", "VR", "VM", ""]:
            raise GenerationError(f"{table_id} has unexpected columns {headers!r}")
        rows = table.findall(f"./{namespace}tbody/{namespace}tr")
        if len(rows) != expected_rows:
            raise GenerationError(
                f"{table_id} has {len(rows)} rows, expected {expected_rows} for DICOM {EDITION}"
            )
        for row in rows:
            cells = [text(cell) for cell in row.findall(f"./{namespace}td")]
            if len(cells) != 6:
                raise GenerationError(f"{table_id} row has {len(cells)} cells")
            match = TAG.fullmatch(cells[0])
            if match is None:
                raise GenerationError(f"{table_id} has invalid tag {cells[0]!r}")
            pattern = "".join(match.groups())
            if pattern in seen:
                raise GenerationError(f"duplicate tag pattern {cells[0]}")
            seen.add(pattern)
            keyword = identifier_text(row.findall(f"./{namespace}td")[2])
            parsed.append((pattern, keyword, cells[3]))
    return parsed


def parse_entries(rows):
    entries = []
    for pattern, keyword, vr_expression in rows:
        vrs = parse_vrs(pattern.replace("x", "0"), vr_expression)
        entries.append((pattern, vrs, keyword))
    expected = sum(TABLE_ROWS.values())
    if len(entries) != expected:
        raise GenerationError(f"found {len(entries)} VR-bearing entries, expected {expected}")
    return entries


def canonical_identifier(value):
    return value.replace("_", "").upper()


def select_tag_constants(rows):
    by_keyword = {}
    for pattern, keyword, _ in rows:
        if not keyword:
            continue
        canonical = canonical_identifier(keyword)
        if canonical in by_keyword:
            raise GenerationError(f"duplicate canonical keyword {keyword!r}")
        by_keyword[canonical] = pattern
    if len(TAG_CONSTANTS) != len(set(TAG_CONSTANTS)):
        raise GenerationError("required tag constants contain duplicates")
    selected = []
    for name in TAG_CONSTANTS:
        pattern = by_keyword.get(canonical_identifier(name))
        if pattern is None or "x" in pattern:
            raise GenerationError(f"cannot resolve exact PS3.6 tag constant {name}")
        selected.append((name, int(pattern, 16)))
    return selected


def parse_uids(root, namespace):
    table = root.find(f".//{namespace}table[@{XML_ID}='table_A-1']")
    if table is None:
        raise GenerationError("missing table_A-1")
    headers = [
        identifier_text(cell)
        for cell in table.findall(f"./{namespace}thead/{namespace}tr/{namespace}th")
    ]
    if headers != ["UID Value", "UID Name", "UID Keyword", "UID Type", "Part"]:
        raise GenerationError(f"table_A-1 has unexpected columns {headers!r}")
    rows = table.findall(f"./{namespace}tbody/{namespace}tr")
    if len(rows) != UID_TABLE_ROWS:
        raise GenerationError(
            f"table_A-1 has {len(rows)} rows, expected {UID_TABLE_ROWS} for DICOM {EDITION}"
        )
    by_keyword = {}
    transfer_syntaxes = []
    seen_uids = set()
    for row in rows:
        cells = [identifier_text(cell) for cell in row.findall(f"./{namespace}td")]
        if len(cells) != 5:
            raise GenerationError(f"table_A-1 row has {len(cells)} cells")
        uid, _, keyword, uid_type, _ = cells
        if len(uid) > 64 or UID.fullmatch(uid) is None:
            raise GenerationError(f"table_A-1 has invalid UID {uid!r}")
        if uid in seen_uids:
            raise GenerationError(f"table_A-1 repeats UID {uid}")
        seen_uids.add(uid)
        if keyword:
            canonical = canonical_identifier(keyword)
            if canonical in by_keyword:
                raise GenerationError(f"table_A-1 repeats UID keyword {keyword}")
            by_keyword[canonical] = uid
        if uid_type == "Transfer Syntax":
            transfer_syntaxes.append(uid)
    if len(transfer_syntaxes) != 63:
        raise GenerationError(
            f"table_A-1 has {len(transfer_syntaxes)} transfer syntaxes, expected 63"
        )
    if len(UID_CONSTANTS) != len(set(UID_CONSTANTS)):
        raise GenerationError("required UID constants contain duplicates")
    constants = []
    for name in UID_CONSTANTS:
        uid = by_keyword.get(canonical_identifier(name))
        if uid is None:
            raise GenerationError(f"cannot resolve PS3.6 UID constant {name}")
        constants.append((name, uid))
    return constants, sorted(transfer_syntaxes)


def rust_identifier(vrs):
    return "VRS_" + "_".join(vrs) if vrs else "VRS_NONE"


def emit(entries, tag_constants, uid_constants, transfer_syntaxes):
    exact = []
    repeating = []
    keywords = []
    for pattern, vrs, keyword in entries:
        value = int(pattern.replace("x", "0"), 16)
        if "x" in pattern:
            mask = int("".join("0" if digit == "x" else "F" for digit in pattern), 16)
            repeating.append((value, mask, vrs, keyword))
        else:
            exact.append((value, vrs, keyword))
        if keyword:
            keywords.append((keyword, value))
    exact.sort()
    repeating.sort()
    if len(exact) != 5222 or len(repeating) != 88:
        raise GenerationError(
            f"unexpected split of {len(exact)} exact and {len(repeating)} repeating entries"
        )

    vr_sets = sorted({vrs for _, vrs, _ in exact} | {vrs for _, _, vrs, _ in repeating})
    lines = [
        f"// @generated by scripts/generate-dicom-dictionary.py from DICOM {EDITION}. Do not edit.",
        f"// Source part06.xml SHA-256 {SOURCE_SHA256}",
        "",
        "use crate::{Tag, Vr};",
        "",
        "/// Standard data element tags used by the Frames DICOM crates.",
        "#[rustfmt::skip]",
        "pub mod tags {",
        "    use crate::Tag;",
        "",
    ]
    lines.extend(
        f"    pub const {name}: Tag = Tag(0x{tag >> 16:04X}, 0x{tag & 0xFFFF:04X});"
        for name, tag in tag_constants
    )
    lines.extend(
        [
            "}",
            "",
            "/// Standard UIDs used by the Frames DICOM crates.",
            "#[rustfmt::skip]",
            "pub mod uids {",
        ]
    )
    lines.extend(f'    pub const {name}: &str = "{uid}";' for name, uid in uid_constants)
    lines.extend(["}", ""])
    lines.append("#[rustfmt::skip]")
    lines.append("const TRANSFER_SYNTAX_UIDS: &[&str] = &[")
    lines.extend(f'    "{uid}",' for uid in transfer_syntaxes)
    lines.extend(["];", ""])
    for vrs in vr_sets:
        body = ", ".join(f"Vr::{vr}" for vr in vrs)
        lines.append(f"const {rust_identifier(vrs)}: &[Vr] = &[{body}];")
    lines.extend(
        [
            "",
            "#[rustfmt::skip]",
            "const ENTRIES: &[(u32, &[Vr], &str)] = &[",
        ]
    )
    lines.extend(
        f'    (0x{tag:08X}, {rust_identifier(vrs)}, "{keyword}"),'
        for tag, vrs, keyword in exact
    )
    lines.extend(["];", ""])
    lines.append("#[rustfmt::skip]")
    lines.append("const REPEATING_ENTRIES: &[(u32, u32, &[Vr], &str)] = &[")
    lines.extend(
        f'    (0x{tag:08X}, 0x{mask:08X}, {rust_identifier(vrs)}, "{keyword}"),'
        for tag, mask, vrs, keyword in repeating
    )
    lines.extend(
        [
            "];",
            "",
            "/// Returns the possible value representations of a standard DICOM tag.",
            "#[must_use]",
            "pub fn dictionary_vrs(tag: Tag) -> &'static [Vr] {",
            "    if tag.0 & 1 != 0 {",
            "        return &[];",
            "    }",
            "    let raw = (u32::from(tag.0) << 16) | u32::from(tag.1);",
            "    if let Ok(index) = ENTRIES.binary_search_by_key(&raw, |entry| entry.0) {",
            "        return ENTRIES[index].1;",
            "    }",
            "    REPEATING_ENTRIES",
            "        .iter()",
            "        .find(|entry| raw & entry.1 == entry.0)",
            "        .map_or(&[], |entry| entry.2)",
            "}",
            "",
            "/// Returns the PS3.6 keyword of a standard DICOM tag.",
            "#[must_use]",
            "pub fn keyword(tag: Tag) -> Option<&'static str> {",
            "    if tag.0 & 1 != 0 {",
            "        return None;",
            "    }",
            "    let raw = (u32::from(tag.0) << 16) | u32::from(tag.1);",
            "    if let Ok(index) = ENTRIES.binary_search_by_key(&raw, |entry| entry.0) {",
            "        return (!ENTRIES[index].2.is_empty()).then_some(ENTRIES[index].2);",
            "    }",
            "    REPEATING_ENTRIES",
            "        .iter()",
            "        .find(|entry| raw & entry.1 == entry.0)",
            "        .and_then(|entry| (!entry.3.is_empty()).then_some(entry.3))",
            "}",
            "",
            "/// Resolves an exact or repeating PS3.6 keyword to its base tag.",
            "#[must_use]",
            "pub fn tag_by_keyword(name: &str) -> Option<Tag> {",
            "    KEYWORD_ENTRIES",
            "        .binary_search_by_key(&name, |entry| entry.0)",
            "        .ok()",
            "        .map(|index| {",
            "            let raw = KEYWORD_ENTRIES[index].1;",
            "            Tag((raw >> 16) as u16, raw as u16)",
            "        })",
            "}",
            "",
            "/// Whether a UID is registered as a Transfer Syntax in the pinned PS3.6 edition.",
            "#[must_use]",
            "pub fn is_transfer_syntax(uid: &str) -> bool {",
            "    TRANSFER_SYNTAX_UIDS.binary_search(&uid).is_ok()",
            "}",
            "",
        ]
    )
    keywords.sort()
    lines.insert(
        lines.index("const ENTRIES: &[(u32, &[Vr], &str)] = &[") - 1,
        "#[rustfmt::skip]\nconst KEYWORD_ENTRIES: &[(&str, u32)] = &[\n"
        + "\n".join(f'    ("{keyword}", 0x{tag:08X}),' for keyword, tag in keywords)
        + "\n];\n",
    )
    return "\n".join(lines)


def arguments():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("source", type=Path, help=f"DICOM PS3.6 {EDITION} part06.xml")
    parser.add_argument("--output", type=Path, default=OUTPUT)
    parser.add_argument("--check", action="store_true")
    return parser.parse_args()


def main():
    options = arguments()
    root, namespace = load_source(options.source)
    rows = parse_dictionary_rows(root, namespace)
    uid_constants, transfer_syntaxes = parse_uids(root, namespace)
    generated = emit(
        parse_entries(rows),
        select_tag_constants(rows),
        uid_constants,
        transfer_syntaxes,
    )
    if options.check:
        if not options.output.is_file():
            raise GenerationError(f"missing generated output {options.output}")
        current = options.output.read_text(encoding="utf-8")
        if current != generated:
            difference = difflib.unified_diff(
                current.splitlines(),
                generated.splitlines(),
                fromfile=str(options.output),
                tofile="fresh generation",
                lineterm="",
            )
            raise GenerationError("generated dictionary is stale\n" + "\n".join(difference))
    else:
        options.output.parent.mkdir(parents=True, exist_ok=True)
        options.output.write_text(generated, encoding="utf-8")


if __name__ == "__main__":
    try:
        main()
    except GenerationError as error:
        print(error, file=sys.stderr)
        raise SystemExit(1) from error
