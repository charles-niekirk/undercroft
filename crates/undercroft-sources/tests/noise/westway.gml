<?xml version="1.0" encoding="UTF-8"?><gml:RectifiedGridCoverage xmlns:gml="http://www.opengis.net/gml/3.2" xmlns:wcscrs="http://www.opengis.net/wcs/service-extension/crs/1.0" xmlns:int="http://www.opengis.net/WCS_service-extension_interpolation/1.0" xmlns:gmlcov="http://www.opengis.net/gmlcov/1.0" xmlns:swe="http://www.opengis.net/swe/2.0" xmlns:xlink="http://www.w3.org/1999/xlink" xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance" gml:id="Road_Noise_Lden_England_Round_4_All">
    <gml:boundedBy>
        <gml:Envelope srsName="http://www.opengis.net/def/crs/EPSG/0/27700" axisLabels="E N" uomLabels="m m" srsDimension="2">
            <gml:lowerCorner>525775.0 181865.0</gml:lowerCorner>
            <gml:upperCorner>525835.0 181925.0</gml:upperCorner>
        </gml:Envelope>
    </gml:boundedBy>
    <gml:domainSet>
        <gml:RectifiedGrid gml:id="grid00__Road_Noise_Lden_England_Round_4_All" dimension="2">
            <gml:limits>
                <gml:GridEnvelope>
                    <gml:low>44313 47568</gml:low>
                    <gml:high>44318 47573</gml:high>
                </gml:GridEnvelope>
            </gml:limits>
            <gml:axisLabels>i j</gml:axisLabels>
            <gml:origin>
                <gml:Point gml:id="p00_Road_Noise_Lden_England_Round_4_All" srsName="http://www.opengis.net/def/crs/EPSG/0/27700">
                    <gml:pos>82650.0 657600.0</gml:pos>
                </gml:Point>
            </gml:origin>
            <gml:offsetVector srsName="http://www.opengis.net/def/crs/EPSG/0/27700">10.0 0.0</gml:offsetVector>
            <gml:offsetVector srsName="http://www.opengis.net/def/crs/EPSG/0/27700">0.0 -10.0</gml:offsetVector>
        </gml:RectifiedGrid>
    </gml:domainSet>
    <gmlcov:rangeType xmlns:gmlcov="http://www.opengis.net/gmlcov/1.0">
        <swe:DataRecord xmlns:swe="http://www.opengis.net/swe/2.0">
            <swe:field name="GRAY_INDEX">
                <swe:Quantity>
                    <swe:description>GRAY_INDEX</swe:description>
                    <swe:uom code="W.m-2.Sr-1"/>
                    <swe:constraint>
                        <swe:AllowedValues>
                            <swe:interval>-96.0 -96.0</swe:interval>
                        </swe:AllowedValues>
                    </swe:constraint>
                    <swe:nilValues>
                        <swe:NilValues>
                            <swe:nilValue reason="http://www.opengis.net/def/nil/OGC/0/unknown">-96.0</swe:nilValue>
                        </swe:NilValues>
                    </swe:nilValues>
                </swe:Quantity>
            </swe:field>
        </swe:DataRecord>
    </gmlcov:rangeType>
    <gml:coverageFunction>
        <gml:GridFunction>
            <gml:sequenceRule axisOrder="+1 +2">Linear</gml:sequenceRule>
            <gml:startPoint>44313 47568</gml:startPoint>
        </gml:GridFunction>
    </gml:coverageFunction>
    <gml:rangeSet>
        <gml:DataBlock>
            <gml:rangeParameters/>
            <tupleList>58.529998779296875 58.470001220703125 58.529998779296875 58.970001220703125 57.95000076293945 57.84000015258789 
58.86000061035156 58.75 59.75 60.31999969482422 58.97999954223633 58.56999969482422 
58.40999984741211 58.81999969482422 60.18000030517578 58.459999084472656 58.779998779296875 59.58000183105469 
58.11000061035156 59.5099983215332 58.7400016784668 58.400001525878906 58.06999969482422 58.16999816894531 
59.5099983215332 60.16999816894531 56.869998931884766 57.41999816894531 56.029998779296875 51.7400016784668 
58.619998931884766 59.290000915527344 58.63999938964844 57.47999954223633 57.63999938964844 54.33000183105469 
</tupleList>
        </gml:DataBlock>
    </gml:rangeSet>
    <gmlcov:metadata xmlns:gmlcov="http://www.opengis.net/gmlcov/1.0">
        <gmlcov:Extension/>
    </gmlcov:metadata>
</gml:RectifiedGridCoverage>
